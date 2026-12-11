use crate::MemberName;

/// The authenticated identity behind an API request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requester {
    BootstrapAdmin,
    Member(MemberName),
}
