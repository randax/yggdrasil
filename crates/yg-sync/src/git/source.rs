//! Where a mirror's objects come from.

use crate::CloneUrl;
use crate::forge::GitAuth;

/// The remote one mirror follows: its clone URL, the credentials that
/// URL needs, and the repo's fetch-depth override. Everything a fetch of
/// that mirror must agree on travels together.
#[derive(Clone, Copy)]
pub struct MirrorSource<'a> {
    pub clone_url: &'a CloneUrl,
    pub auth: Option<&'a GitAuth>,
    pub depth: Option<i32>,
}

impl MirrorSource<'_> {
    pub(super) fn depth_arg(&self) -> Option<String> {
        self.depth.map(|depth| format!("--depth={depth}"))
    }
}

/// Mirror branches only — not `refs/*`, which on GitHub would drag in
/// every change request's head. `clone --bare` configures no fetch
/// refspec, so every fetch names this one.
pub(super) const BRANCH_REFSPEC: &str = "+refs/heads/*:refs/heads/*";

/// The depth arguments of a fetch into `mirror`. Git never deepens a
/// shallow mirror on its own: when the depth override is gone but the
/// mirror is still shallow, ask for the rest of history explicitly.
pub(super) fn depth_args<'a>(
    mirror: &std::path::Path,
    depth_arg: Option<&'a str>,
) -> impl Iterator<Item = &'a str> {
    let unshallow = depth_arg.is_none() && mirror.join("shallow").exists();
    depth_arg
        .into_iter()
        .chain(unshallow.then_some("--unshallow"))
}
