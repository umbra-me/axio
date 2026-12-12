//! Pending additions and the trusted review transition.

use super::{
    Entry, PersonStore, Provenance, SCOPE_BYTES, Scope, ScopeFile, Store, StoreDir, Tombstones,
    VERSION, check_text, invalid, is_hex, json_bytes, now_ms, random_id, read_json, replace,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::PathBuf};

const FILE: &str = "pending.json";
const MAX_PROPOSALS: usize = 100;

/// The tool adapter assigns this from its authenticated session or run.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProposalSource {
    Model {
        #[serde(skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    Companion {
        #[serde(skip_serializing_if = "Option::is_none")]
        run: Option<String>,
    },
}

impl From<ProposalSource> for Provenance {
    fn from(source: ProposalSource) -> Self {
        match source {
            ProposalSource::Model { session } => Self::Model { session },
            ProposalSource::Companion { run } => Self::Companion { run },
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub id: String,
    pub project_root: Option<PathBuf>,
    pub target_revision: u64,
    pub text: String,
    pub created_ms: u64,
    pub source: ProposalSource,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    version: u32,
    proposals: Vec<Proposal>,
}

impl Store<'_> {
    /// Saves a proposal against the scope revision the person will review.
    pub fn propose(
        &self,
        scope: &Scope,
        source: ProposalSource,
        text: &str,
    ) -> Result<Proposal, String> {
        check_text(text)?;
        if !Provenance::from(source.clone()).valid() {
            return Err("invalid memory proposal source".into());
        }
        let (dir, _lock) = self.lock_directory()?;
        let target_revision = ScopeFile::new(&dir, scope, false)?.read(scope)?.revision;
        let mut pending = Pending::read(&dir)?;
        if pending.proposals.len() >= MAX_PROPOSALS {
            return Err("too many pending memory proposals".into());
        }
        let proposal = Proposal {
            id: random_id()?,
            project_root: scope.0.clone(),
            target_revision,
            text: text.into(),
            created_ms: now_ms(),
            source,
        };
        pending.proposals.push(proposal.clone());
        pending.save(&dir)?;
        Ok(proposal)
    }
}

impl PersonStore<'_> {
    pub fn pending(&self) -> Result<Vec<Proposal>, String> {
        let Some(dir) = self.0.directory(false)? else {
            return Ok(Vec::new());
        };
        Ok(Pending::read(&dir)?.proposals)
    }

    pub fn reject(&self, proposal_id: &str) -> Result<(), String> {
        let (dir, _lock) = self.0.lock_directory()?;
        let mut pending = Pending::read(&dir)?;
        let index = pending.find(proposal_id)?;
        pending.proposals.remove(index);
        pending.save(&dir)
    }

    /// Approve only after the person has reviewed this ID and revision.
    pub fn approve(&self, proposal_id: &str, expected_revision: u64) -> Result<Entry, String> {
        let (dir, _lock) = self.0.lock_directory()?;
        let mut pending = Pending::read(&dir)?;
        let index = pending.find(proposal_id)?;
        let proposal = pending.proposals.remove(index);
        if expected_revision != proposal.target_revision {
            return Err("memory proposal revision changed; review a new proposal".into());
        }
        let scope = match proposal.project_root {
            Some(ref root) => Scope::project(root)?,
            None => Scope::global(),
        };
        if scope.0 != proposal.project_root {
            return Err("memory proposal project root changed".into());
        }
        if Tombstones::read(&dir)?.contains(&scope, &proposal.text) {
            return Err("memory proposal matches previously deleted text".into());
        }
        let timestamp = now_ms().max(proposal.created_ms);
        let entry = Entry {
            id: proposal.id,
            text: proposal.text,
            created_ms: timestamp,
            updated_ms: timestamp,
            provenance: proposal.source.into(),
        };
        Store::change_locked(&dir, &scope, expected_revision, |entries, _| {
            if entries.iter().any(|e| e.id == entry.id) {
                return Err("memory proposal is already an entry".into());
            }
            entries.push(entry.clone());
            Ok(())
        })?;
        // The new scope revision makes a proposal left by failed cleanup
        // unusable. The person can dismiss any leftover pending record.
        let _ = pending.save(&dir);
        Ok(entry)
    }
}

impl Pending {
    fn read(dir: &StoreDir) -> Result<Self, String> {
        let Some(pending) = read_json::<Self>(dir, FILE, SCOPE_BYTES)? else {
            return Ok(Self {
                version: VERSION,
                proposals: Vec::new(),
            });
        };
        let mut ids = HashSet::new();
        if pending.version != VERSION
            || pending.proposals.len() > MAX_PROPOSALS
            || pending.proposals.iter().any(|p| {
                !is_hex(&p.id, 32)
                    || !ids.insert(&p.id)
                    || p.project_root
                        .as_ref()
                        .is_some_and(|path| !path.is_absolute())
                    || check_text(&p.text).is_err()
                    || !Provenance::from(p.source.clone()).valid()
            })
        {
            return Err(invalid(FILE));
        }
        Ok(pending)
    }

    fn find(&self, id: &str) -> Result<usize, String> {
        self.proposals
            .iter()
            .position(|proposal| proposal.id == id)
            .ok_or_else(|| "memory proposal not found".into())
    }

    fn save(&self, dir: &StoreDir) -> Result<(), String> {
        let bytes = json_bytes(self, SCOPE_BYTES, FILE)?;
        replace(dir, FILE, &bytes)
    }
}
