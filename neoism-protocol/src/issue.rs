//! Hosted issue operations. As with pull requests, the repository is resolved by the host
//! from the workspace, never named by a client.

use crate::pull_request::PullRequestErrorKind;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IssueSummary {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: String,
    /// `OPEN` or `CLOSED`, as the host spells it.
    pub state: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub comments: u32,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IssueComment {
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IssueDetail {
    pub summary: IssueSummary,
    pub body: String,
    pub created_at: String,
    pub comments: Vec<IssueComment>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum IssueFilter {
    #[default]
    Open,
    Closed,
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum IssueRequest {
    /// `query` is the host's own search text; `mine` keeps issues assigned to the viewer.
    List { query: String, filter: IssueFilter, mine: bool },
    Read { number: u64 },
    Comment { number: u64, body: String },
}

impl IssueRequest {
    pub fn is_mutation(&self) -> bool { matches!(self, Self::Comment { .. }) }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IssueReply {
    Listed { items: Vec<IssueSummary> },
    Detail { detail: IssueDetail },
    Commented { number: u64 },
    Error { kind: PullRequestErrorKind, message: String },
}
