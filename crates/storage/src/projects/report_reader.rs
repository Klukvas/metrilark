//! Who reads a report: a session, a read token (ADR-0013), or an export job for
//! its requester (4-06 S11b).
use crate::tenancy::ReadToken;
use metrilark_identity::SessionDigest;
use uuid::Uuid;

/// The admission a report read repeats in its own transaction.
#[derive(Debug, Clone, Copy)]
pub enum ReportReader<'a> {
    /// The request's session, as every report route reads.
    Session(&'a SessionDigest),
    /// A read token: still live, its user's membership capped at viewer, and
    /// only the organization it was issued for.
    Token(&'a ReadToken),
    /// An export job: its requester's membership, the rule's step-up and the
    /// project's state, with no session and only the job's own project.
    Export(&'a ExportReader),
}

impl<'a> From<&'a SessionDigest> for ReportReader<'a> {
    fn from(digest: &'a SessionDigest) -> Self {
        Self::Session(digest)
    }
}

impl<'a> From<&'a ReadToken> for ReportReader<'a> {
    fn from(token: &'a ReadToken) -> Self {
        Self::Token(token)
    }
}

impl<'a> From<&'a ExportReader> for ReportReader<'a> {
    fn from(job: &'a ExportReader) -> Self {
        Self::Export(job)
    }
}

/// The requester and scope of one claimed export, taken from its row only:
/// a read outside its organization and project is not found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReader {
    pub(crate) requester: Uuid,
    pub(crate) organization: Uuid,
    pub(crate) project: Uuid,
}

impl ExportReader {
    pub(crate) fn new(requester: Uuid, organization: Uuid, project: Uuid) -> Self {
        Self {
            requester,
            organization,
            project,
        }
    }

    pub fn organization(&self) -> Uuid {
        self.organization
    }

    pub fn project(&self) -> Uuid {
        self.project
    }

    pub(crate) fn covers(&self, organization: Uuid, project: Uuid) -> bool {
        self.organization == organization && self.project == project
    }
}
