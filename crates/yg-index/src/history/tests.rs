use std::path::Path;

use yg_oid::ObjectId;
use yg_shard::{CommitFact, EdgeKind, HistoryFacts, NodeKind, RepoPath};

use super::{graph_from_facts, is_ancestor, is_complete_mirror, merge_facts, walk_history};

fn fact(sha: char, committed_at: i64, name: &str) -> CommitFact {
    CommitFact {
        sha: ObjectId::try_from(sha.to_string().repeat(40).as_str()).unwrap(),
        committed_at,
        author_name: name.into(),
        author_email: "alice@example.com".into(),
        subject: "edit".into(),
        paths: ["b.go", "a.go"]
            .map(|path| RepoPath::try_from(path).unwrap())
            .into(),
    }
}

#[test]
fn merging_disjoint_facts_orders_them_canonically() {
    let old = fact('a', 1, "Alice");
    let newest = fact('c', 3, "Alice (new)");
    let side = fact('b', 2, "Alice (side)");
    let merged = merge_facts(
        HistoryFacts::new(vec![old.clone()]),
        HistoryFacts::new(vec![side.clone(), newest.clone()]),
    );
    let canonical = |mut commit: CommitFact| {
        commit.paths.sort_unstable();
        commit
    };
    assert_eq!(merged.commits(), [newest, side, old].map(canonical));
}

#[test]
fn graph_derivation_is_order_independent_including_contributor_name_and_paths() {
    // Committer dates can tie across either branch; the sha breaks ties.
    let collected = vec![
        fact('c', 1, "old"),
        fact('b', 2, "tie"),
        fact('a', 2, "winner"),
    ];
    let mut shuffled = collected.clone();
    shuffled.reverse();
    for commit in &mut shuffled {
        commit.paths.reverse();
    }
    let graph = graph_from_facts(&HistoryFacts::new(collected));
    assert_eq!(graph, graph_from_facts(&HistoryFacts::new(shuffled)));
    let contributor = graph
        .nodes
        .iter()
        .find(|node| node.kind == NodeKind::Contributor)
        .unwrap();
    assert_eq!(contributor.name.as_deref(), Some("winner"));
    let commits: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Commit)
        .map(|n| n.id.as_str())
        .collect();
    assert_eq!(
        commits,
        [
            format!("commit:{}", "a".repeat(40)),
            format!("commit:{}", "b".repeat(40)),
            format!("commit:{}", "c".repeat(40))
        ]
    );
}

struct Repo(tempfile::TempDir);

impl Repo {
    fn new() -> Self {
        let repo = Self(tempfile::tempdir().unwrap());
        repo.git(&["init", "-b", "main"]);
        repo.git(&["config", "user.name", "Fixture"]);
        repo.git(&["config", "user.email", "fixture@example.com"]);
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn git_dir(&self) -> std::path::PathBuf {
        self.path().join(".git")
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_at(args, 1_000_000_000)
    }

    fn git_at(&self, args: &[&str], time: i64) -> String {
        let date = format!("{time} +0000");
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(self.path())
            .args(args)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().into()
    }

    fn write(&self, path: &str, contents: &str) {
        std::fs::write(self.path().join(path), contents).unwrap();
    }

    fn commit(&self, message: &str, time: i64) -> ObjectId {
        self.git(&["add", "-A"]);
        self.git_at(&["commit", "-m", message], time);
        self.head()
    }

    fn head(&self) -> ObjectId {
        ObjectId::try_from(self.git(&["rev-parse", "HEAD"]).as_str()).unwrap()
    }

    async fn full(&self, head: &ObjectId) -> HistoryFacts {
        walk_history(&self.git_dir(), head, None).await.unwrap()
    }

    async fn advance(
        &self,
        old: &ObjectId,
        new: &ObjectId,
        stored: HistoryFacts,
        expected_walked: usize,
    ) -> HistoryFacts {
        assert!(is_complete_mirror(&self.git_dir()).await);
        assert!(is_ancestor(&self.git_dir(), old, new).await);
        let range = walk_history(&self.git_dir(), new, Some(old)).await.unwrap();
        assert_eq!(range.commits().len(), expected_walked);
        let merged = merge_facts(stored, range);
        let full = self.full(new).await;
        assert_eq!(merged, full, "the stored facts must equal the full walk");
        assert_eq!(
            graph_from_facts(&merged),
            graph_from_facts(&full),
            "the complete graphs must match exactly"
        );
        merged
    }
}

#[tokio::test]
async fn ordinary_push_walks_only_new_commits() {
    let repo = Repo::new();
    repo.write("a.go", "first\n");
    let initial = repo.commit("initial", 1_000_000_000);
    let stored = repo.full(&initial).await;
    repo.write("a.go", "second\n");
    repo.commit("edit", 1_000_000_001);
    repo.write("b.go", "third\n");
    let head = repo.commit("another edit", 1_000_000_001);
    repo.advance(&initial, &head, stored, 2).await;
}

#[tokio::test]
async fn merging_an_older_side_branch_preserves_full_history() {
    let repo = Repo::new();
    repo.write("a.go", "initial\n");
    repo.commit("initial", 1_000_000_000);
    repo.git(&["checkout", "-b", "side"]);
    repo.write("b.go", "side branch\n");
    let older = repo.commit("older side commit", 1_000_000_001);
    repo.git(&["checkout", "main"]);
    repo.write("a.go", "main edit\n");
    let old = repo.commit("edit main", 1_000_000_002);
    let stored = repo.full(&old).await;

    repo.git_at(
        &["merge", "--no-ff", "-m", "merge side", "side"],
        1_000_000_003,
    );
    let merge = repo.head();
    let merged = repo.advance(&old, &merge, stored, 2).await;
    assert_eq!(merged.commits().len(), 4);
    assert_eq!(merged.commits()[2].sha, older);
    // Default --name-only has no paths for the merge record.
    assert!(merged.commits()[0].paths.is_empty());

    // Two consecutive commits without paths must still consume exactly
    // their own NUL frames, including when another push walks that range.
    repo.git_at(&["commit", "--allow-empty", "-m", "empty"], 1_000_000_004);
    let empty = repo.head();
    repo.write("a.go", "after merge\n");
    let head = repo.commit("post-merge edit", 1_000_000_005);
    let merged = repo.advance(&merge, &head, merged, 2).await;
    assert_eq!(merged.commits().len(), 6);
    assert_eq!(merged.commits()[0].paths, ["a.go"]);
    assert_eq!(merged.commits()[1].sha, empty);
    assert_eq!(merged.commits()[2].sha, merge);
    assert!(merged.commits()[1].paths.is_empty());
    assert!(merged.commits()[2].paths.is_empty());
}

#[tokio::test]
async fn rename_and_deleted_then_restored_paths_retain_older_touches() {
    let repo = Repo::new();
    repo.write("old.go", "old file\n");
    let initial = repo.commit("initial", 1_000_000_000);
    let stored = repo.full(&initial).await;

    repo.git(&["mv", "old.go", "new.go"]);
    let renamed = repo.commit("rename", 1_000_000_001);
    let merged = repo.advance(&initial, &renamed, stored, 1).await;
    assert_eq!(merged.commits()[0].paths, ["new.go", "old.go"]);

    repo.git(&["rm", "new.go"]);
    let deleted = repo.commit("delete", 1_000_000_002);
    let merged = repo.advance(&renamed, &deleted, merged, 1).await;
    repo.write("new.go", "restored\n");
    let restored = repo.commit("restore", 1_000_000_003);
    let merged = repo.advance(&deleted, &restored, merged, 1).await;
    let graph = graph_from_facts(&merged);
    let touches: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Touches && edge.dst == "file:new.go")
        .map(|edge| edge.src.clone())
        .collect();
    assert_eq!(
        touches,
        [
            format!("commit:{restored}"),
            format!("commit:{deleted}"),
            format!("commit:{renamed}")
        ]
    );
}

#[tokio::test]
async fn rewritten_history_and_missing_previous_commit_are_not_ancestors() {
    let repo = Repo::new();
    repo.write("a.go", "initial\n");
    let initial = repo.commit("initial", 1_000_000_000);
    repo.write("a.go", "abandoned edit\n");
    let old = repo.commit("abandoned", 1_000_000_001);
    repo.git(&["reset", "--hard", initial.as_str()]);
    repo.write("a.go", "rewritten edit\n");
    let head = repo.commit("rewrite", 1_000_000_002);

    assert!(!is_ancestor(&repo.git_dir(), &old, &head).await);
    let missing = ObjectId::try_from("deadbeefdeadbeefdeadbeefdeadbeefdeadbeef").unwrap();
    assert!(!is_ancestor(&repo.git_dir(), &missing, &head).await);
    let full = repo.full(&head).await;
    assert_eq!(full.commits().len(), 2);
    assert!(full.commits().iter().all(|commit| commit.sha != old));
}

#[tokio::test]
async fn a_shallow_or_missing_mirror_is_not_complete() {
    let repo = Repo::new();
    repo.write("a.go", "initial\n");
    repo.commit("initial", 1_000_000_000);
    repo.write("a.go", "more\n");
    repo.commit("more", 1_000_000_001);

    let cache = tempfile::tempdir().unwrap();
    let mirror = cache.path().join("shallow.git");
    repo.git(&[
        "clone",
        "--bare",
        "--depth=1",
        &format!("file://{}", repo.path().display()),
        mirror.to_str().unwrap(),
    ]);
    assert!(is_complete_mirror(&repo.git_dir()).await);
    assert!(!is_complete_mirror(&mirror).await);
    assert!(!is_complete_mirror(&cache.path().join("missing.git")).await);
}
