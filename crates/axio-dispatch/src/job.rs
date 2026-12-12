use crate::{
    run::Occurrence,
    time::{Clock, Date, Schedule, Slot},
};
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Schedule,
    Routine,
    Workflow,
    Webhook,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Session {
    Continue(PathBuf),
    Fresh,
    New,
    Companion(PathBuf),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Destination {
    Continue,
    Fresh,
    New,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Quiet {
    Defer,
    Fire,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Zone {
    Host,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Workflow {
    pub name: String,
    pub hash: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Definition {
    pub kind: Kind,
    pub project: Option<PathBuf>,
    pub session: Session,
    pub prompt: Option<String>,
    pub workflow: Option<Workflow>,
    pub schedule: Schedule,
    pub zone: Zone,
    pub destination: Destination,
    pub quiet: Quiet,
    pub model: Option<String>,
    pub tools: Vec<String>,
}

impl Definition {
    pub fn prompt(prompt: String, schedule: Schedule) -> Self {
        Self {
            kind: Kind::Schedule,
            project: None,
            session: Session::Fresh,
            prompt: Some(prompt),
            workflow: None,
            schedule,
            zone: Zone::Host,
            destination: Destination::Fresh,
            quiet: Quiet::Fire,
            model: None,
            tools: ["Read", "Grep", "Glob"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }
    }
}

pub const DEFAULT_TIMEOUT_MINUTES: u16 = 30;
pub const MAX_TIMEOUT_MINUTES: u16 = 120;

fn default_timeout() -> u16 {
    DEFAULT_TIMEOUT_MINUTES
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub paused: bool,
    pub approved_hash: Option<String>,
    pub approval_generation: Option<u64>,
    #[serde(default = "default_timeout")]
    pub timeout_minutes: u16,
    pub first_slot: Option<Slot>,
    #[serde(flatten)]
    pub definition: Definition,
    pub next_due_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_civil_date: Option<Date>,
    pub grace_ms: i64,
    pub expires_ms: Option<i64>,
}

impl Job {
    pub fn new(definition: Definition, clock: &dyn Clock) -> io::Result<Self> {
        let slot = definition.schedule.first(clock, clock.now())?;
        let grace_ms = definition.schedule.grace_ms();
        let expires_ms = matches!(definition.schedule, Schedule::Once { .. })
            .then(|| slot.due_ms.saturating_add(grace_ms));
        let job = Self {
            id: crate::new_id()?,
            enabled: false,
            paused: false,
            approved_hash: None,
            approval_generation: None,
            timeout_minutes: default_timeout(),
            first_slot: Some(slot),
            definition,
            next_due_ms: slot.due_ms,
            next_civil_date: slot.date,
            grace_ms,
            expires_ms,
        };
        job.validate()?;
        Ok(job)
    }

    pub fn validate(&self) -> io::Result<()> {
        self.definition.schedule.validate()?;
        let civil = matches!(
            self.definition.schedule,
            Schedule::Daily { .. } | Schedule::Weekdays { .. }
        );
        let once = matches!(self.definition.schedule, Schedule::Once { .. });
        if self.id.is_empty()
            || self.id.len() > 64
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || civil != self.next_civil_date.is_some()
            || once != self.expires_ms.is_some()
            || self.grace_ms < 0
            || !(1..=MAX_TIMEOUT_MINUTES).contains(&self.timeout_minutes)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid dispatch job",
            ));
        }
        Ok(())
    }

    pub fn hash(&self) -> io::Result<String> {
        crate::sha256(&(
            self.id.as_str(),
            &self.definition,
            self.grace_ms,
            self.expires_ms,
            self.first_slot,
            self.timeout_minutes,
        ))
    }

    pub(crate) fn approve(&mut self, hash: String, generation: u64) {
        self.approved_hash = Some(hash);
        self.approval_generation = Some(generation);
        self.enabled = true;
        self.paused = false;
    }

    pub fn slot(&self) -> Slot {
        let due_ms = match self.definition.schedule {
            Schedule::Once { at_ms } => at_ms,
            _ => self.next_due_ms,
        };
        Slot {
            due_ms,
            date: self.next_civil_date,
        }
    }

    pub fn key(&self) -> String {
        self.key_for(self.slot())
    }

    pub fn key_for(&self, slot: Slot) -> String {
        if matches!(self.definition.schedule, Schedule::Once { .. }) {
            Occurrence::once(&self.id)
        } else {
            slot.occurrence(&self.id)
        }
    }
}
