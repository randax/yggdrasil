//! Recognizing a remote that will never serve a request for object ids.

use crate::git::GitRunError;

/// What git prints (in the C locale every git child runs in) when the
/// remote refuses a want: protocol v0/v1 servers that only serve
/// advertised objects, and any server asked for an object it no longer
/// has. Matched as English prose, like rate limits are.
const REFUSALS: [&str; 2] = [
    "does not allow request for unadvertised object",
    "not our ref",
];

/// Whether a failed blob request is the remote's refusal to serve the
/// requested ids, which repeats on every retry, rather than a transient
/// failure of the transfer.
pub(super) fn remote_refuses_wants(error: &GitRunError) -> bool {
    error
        .exit()
        .is_some_and(|exit| is_want_refusal(exit.diagnostic()))
}

fn is_want_refusal(stderr: &str) -> bool {
    REFUSALS.iter().any(|refusal| stderr.contains(refusal))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from git 2.54 fetching blob ids from a `file://` remote.
    #[test]
    fn recognizes_gits_refusal_diagnostics() {
        for stderr in [
            // Protocol v0/v1, uploadpack.allowAnySHA1InWant=false.
            "error: Server does not allow request for unadvertised object \
             0cfbf08886fca9a91cb753ec8734c84fcbe52c9f",
            // Protocol v2 (or allowAnySHA1InWant=true): the object was
            // rewritten away upstream.
            "fatal: git upload-pack: not our ref 0cfbf08886fca9a91cb753ec8734c84fcbe52c9f\n\
             fatal: remote error: upload-pack: not our ref \
             0cfbf08886fca9a91cb753ec8734c84fcbe52c9f",
        ] {
            assert!(is_want_refusal(stderr), "{stderr}");
        }
    }

    #[test]
    fn transient_failures_are_not_refusals() {
        for stderr in [
            "",
            "fatal: unable to access 'https://forge.example/r.git/': The requested URL \
             returned error: 429",
            "fatal: unable to access 'https://forge.example/r.git/': The requested URL \
             returned error: 502",
            "fatal: unable to access 'http://127.0.0.1:9/x.git/': Failed to connect to \
             127.0.0.1 port 9 after 0 ms: Couldn't connect to server",
            "fatal: '/srv/gone' does not appear to be a git repository\n\
             fatal: Could not read from remote repository.",
            "error: RPC failed; curl 28 Operation too slow. Less than 1024 bytes/sec \
             transferred the last 60 seconds\nfatal: expected 'packfile'",
        ] {
            assert!(!is_want_refusal(stderr), "{stderr}");
        }
    }
}
