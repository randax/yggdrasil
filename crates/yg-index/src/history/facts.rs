use std::cmp::Ordering;

use yg_shard::{CommitFact, CommitSha, HistoryFacts};

/// Descending committer time, then ascending full sha: independent of
/// ancestry traversal or the order in which facts are collected.
pub(super) fn commit_order(a: &CommitFact, b: &CommitFact) -> Ordering {
    b.committed_at
        .cmp(&a.committed_at)
        .then_with(|| a.sha.cmp(&b.sha))
}

/// A successful ancestor check makes a previous..head range disjoint from
/// the stored history. The union is exactly the full head's reachable set.
pub(crate) fn merge_facts(mut base: HistoryFacts, range: HistoryFacts) -> HistoryFacts {
    base.commits.extend(range.commits);
    base.commits.sort_unstable_by(commit_order);
    base
}

/// Parse the NUL-framed `git log -z` output into unfiltered commit facts.
///
/// Each record contains the five header fields (%H %ct %an %ae %s, each
/// NUL-terminated), then the --name-only paths (NUL-terminated), followed
/// by a NUL record separator. Git prefixes only the first path with a
/// newline. NUL framing keeps arbitrary message/author/path bytes from
/// masquerading as separators; malformed sha/date records are skipped as
/// a second guard against misframing.
pub(super) fn parse_history(log: &str) -> HistoryFacts {
    let mut commits = Vec::new();
    let mut tokens = log.split('\0');
    while let Some(sha) = tokens.next() {
        if sha.is_empty() {
            continue;
        }
        let (Some(ct), Some(name), Some(email), Some(subject)) =
            (tokens.next(), tokens.next(), tokens.next(), tokens.next())
        else {
            break;
        };
        let mut paths = Vec::new();
        let mut first_path = true;
        for token in tokens.by_ref() {
            if token.is_empty() {
                break;
            }
            let path = if first_path {
                token.strip_prefix('\n').unwrap_or(token)
            } else {
                token
            };
            first_path = false;
            if !path.is_empty() {
                paths.push(path.to_owned());
            }
        }

        let Ok(sha) = CommitSha::try_from(sha) else {
            continue;
        };
        let Ok(committed_at) = ct.parse::<i64>() else {
            continue;
        };
        paths.sort_unstable();
        commits.push(CommitFact {
            sha,
            committed_at,
            author_name: name.to_owned(),
            author_email: email.trim().to_owned(),
            subject: subject.to_owned(),
            paths,
        });
    }
    commits.sort_unstable_by(commit_order);
    HistoryFacts { commits }
}
