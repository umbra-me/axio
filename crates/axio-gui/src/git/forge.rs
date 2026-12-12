use super::command::{BranchName, PersonConfirmation};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RemoteAction {
    Push {
        remote: String,
        branch: BranchName,
    },
    CreatePullRequest {
        repository: String,
        head: BranchName,
        base: BranchName,
        title: String,
        body: String,
    },
    MergePullRequest {
        repository: String,
        number: u64,
    },
}

impl RemoteAction {
    pub fn confirm(self, id: u64, confirmation: PersonConfirmation) -> ConfirmedMutation {
        match confirmation {
            PersonConfirmation::Confirmed => ConfirmedMutation { id, action: self },
        }
    }
}

#[derive(Debug)]
pub(crate) struct ConfirmedMutation {
    id: u64,
    action: RemoteAction,
}

impl ConfirmedMutation {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn action(&self) -> &RemoteAction {
        &self.action
    }

    pub fn finish(&self, reply: ForgeReply) -> Result<ForgeOutcome, ReplyMismatch> {
        if reply.request_id != self.id {
            return Err(ReplyMismatch::RequestId);
        }
        match (&self.action, &reply.outcome) {
            (RemoteAction::Push { .. }, ForgeOutcome::Pushed)
            | (RemoteAction::CreatePullRequest { .. }, ForgeOutcome::PullRequestCreated { .. })
            | (RemoteAction::MergePullRequest { .. }, ForgeOutcome::PullRequestMerged)
            | (_, ForgeOutcome::Rejected(_)) => Ok(reply.outcome),
            _ => Err(ReplyMismatch::Operation),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct ForgeReply {
    pub request_id: u64,
    pub outcome: ForgeOutcome,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ForgeOutcome {
    Pushed,
    PullRequestCreated { number: u64 },
    PullRequestMerged,
    Rejected(ForgeError),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ForgeError {
    AuthNeeded,
    Conflict,
    NonFastForward,
    Other,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum ReplyMismatch {
    RequestId,
    Operation,
}
