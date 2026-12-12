use crate::{
    identity::Pin,
    job::{Job, Kind, Quiet, Session},
    run::{Journal, Occurrence, Run, State},
    store::{LEASE_MS, Locked, Store},
    time::{Clock, Due, MINUTE_MS, Schedule, disposition},
};
use axio_core::{
    child::{Spec, perm_spec},
    hooks,
    permissions::{Mode, Permissions, Rule, Verdict, project_rules},
    settings::{Decision, Settings, Trust},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const HEARTBEAT_MS: i64 = 30_000;
const TICK_BUDGET_MS: i64 = 50_000;

struct Deadline {
    wall_ms: i64,
    started: Instant,
    budget: Duration,
}

impl Deadline {
    fn new(now: i64, budget_ms: i64) -> Self {
        Self {
            wall_ms: now.saturating_add(budget_ms),
            started: Instant::now(),
            budget: Duration::from_millis(budget_ms as u64),
        }
    }

    fn expired(&self, now: i64) -> bool {
        now >= self.wall_ms || self.started.elapsed() >= self.budget
    }
}

pub struct Launch {
    pub spec: Spec,
    policy: Permissions,
    definition_digest: String,
    capability_roots: Vec<PathBuf>,
    pins: Vec<Pin>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Manifest<'a> {
    definition_digest: &'a str,
    launch: &'a Spec,
    capability_roots: &'a [PathBuf],
    path_identities: &'a [Pin],
    environment_allowlist: &'a [&'a str],
    hooks_digest: Option<&'a str>,
    mcp_digest: Option<&'a str>,
}

impl Launch {
    pub(crate) fn manifest(&self) -> Manifest<'_> {
        Manifest {
            definition_digest: &self.definition_digest,
            launch: &self.spec,
            capability_roots: &self.capability_roots,
            path_identities: &self.pins,
            environment_allowlist: &[],
            hooks_digest: None,
            mcp_digest: None,
        }
    }

    pub(crate) fn digest(&self) -> io::Result<String> {
        crate::sha256(&self.manifest())
    }

    fn verify_paths(&self) -> io::Result<()> {
        if self.pins.iter().all(Pin::matches) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "launch path identity changed",
            ))
        }
    }
}

pub trait Runner {
    fn available(&self) -> bool;
    /// Returns after starting a child in an independently cancellable group.
    fn start(&self, run: &Run, launch: &Launch) -> io::Result<Box<dyn Child + '_>>;
}

pub trait Child {
    fn pid(&self) -> u32;
    /// Returns promptly so the supervisor can observe cancellation.
    fn poll(&mut self) -> io::Result<Event>;
    fn stop_group(&mut self) -> io::Result<()>;
}

pub enum Event {
    Running,
    Done,
    Failed,
    Ask(Box<ToolRequest>),
}

/// The binary has no live runner until the owner approves unattended model
/// use and the launch adapter can enforce the dispatched tool policy.
pub struct UnattendedModelGate;

impl Runner for UnattendedModelGate {
    fn available(&self) -> bool {
        false
    }

    fn start(&self, _: &Run, _: &Launch) -> io::Result<Box<dyn Child + '_>> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unattended model firing is disabled",
        ))
    }
}

pub fn tick(store: &Store, clock: &dyn Clock, runner: &dyn Runner) -> io::Result<usize> {
    if matches!(store.config(), Ok(config) if !config.enabled) && !store.has_unowned_jobs()? {
        return Ok(0);
    }
    let now = clock.now();
    let deadline = Deadline::new(now, TICK_BUDGET_MS);
    let Some(lock) = store.lock(now)? else {
        return Ok(0);
    };
    let config = lock.config()?;
    let mut jobs = lock.checked_jobs()?;
    if !config.enabled {
        return Ok(0);
    }
    let mut journal = Journal::read_at(&lock, clock)?;

    let mut work = BTreeSet::new();
    let mut changed = false;
    let mut interrupted = Vec::new();
    for mut run in journal
        .entries()
        .filter(|run| run.active())
        .cloned()
        .collect::<Vec<_>>()
    {
        match run.state {
            State::Claimed if run.is_manual() && now.saturating_sub(run.at_ms) <= LEASE_MS => (),
            State::Claimed if !run.is_manual() && !session_started(&run) => {
                work.insert(run.occurrence);
            }
            State::Claimed
            | State::Running
            | State::Heartbeat
            | State::Cancelled
            | State::TimedOut
                if run.state == State::Claimed || now.saturating_sub(run.at_ms) > LEASE_MS =>
            {
                if let Some(job) = jobs.iter_mut().find(|job| job.id == run.job_id) {
                    job.paused = true;
                    changed = true;
                }
                run.transition(
                    State::Paused,
                    now,
                    Some("interrupted execution requires a person"),
                );
                interrupted.push(run);
            }
            _ => (),
        }
    }

    if changed {
        lock.write_jobs(&jobs)?;
        changed = false;
    }
    for run in interrupted {
        journal.record(&lock, run)?;
    }

    let minute = config
        .quiet_hours
        .map(|_| clock.local(now).map(|t| t.minute()))
        .transpose()?;
    for job in &mut jobs {
        if !job.enabled
            || job.paused
            || job.definition.kind == Kind::Webhook
            || (!runner.available() && job.definition.kind != Kind::Workflow)
        {
            continue;
        }
        let schedule = &job.definition.schedule;
        let slot = schedule.refresh(clock, job.slot())?;
        if slot.due_ms != job.next_due_ms {
            job.next_due_ms = slot.due_ms;
            changed = true;
        }
        let key = job.key_for(slot);
        let due = disposition(now, slot, job.grace_ms, job.expires_ms);
        if due == Due::Future {
            continue;
        }
        if let (Quiet::Defer, Some(hours), Some(minute)) =
            (job.definition.quiet, config.quiet_hours, minute)
            && hours.contains(minute)
        {
            work.remove(&key);
            continue;
        }
        let next = schedule.advance(clock, slot, now)?;
        let current = match journal.get(&key) {
            Some(existing) => existing.clone(),
            None => {
                let hash = job
                    .approved_hash
                    .as_deref()
                    .ok_or_else(|| missing("job has no approval"))?;
                let mut run = Run::new(&job.id, &key, hash, now, due == Due::Fire { late: true })?;
                run.admit_scheduled(slot);
                if matches!(due, Due::Fire { .. }) {
                    journal.claim(&lock, run)?
                } else {
                    let (state, reason) = if due == Due::Expired {
                        (State::Expired, "one-shot expired")
                    } else {
                        (State::Missed, "outside catch-up grace")
                    };
                    run.transition(state, now, Some(reason));
                    journal.record(&lock, run.clone())?;
                    run
                }
            }
        };
        if current.state == State::Claimed && !current.is_manual() {
            work.insert(key);
        }
        if let Some(next) = next {
            job.next_due_ms = next.due_ms;
            job.next_civil_date = next.date;
            changed = true;
        } else if !current.active() {
            job.enabled = false;
            changed = true;
        }
    }
    if changed {
        lock.write_jobs(&jobs)?;
    }
    drop(lock);

    let mut started = 0;
    for key in work {
        if deadline.expired(clock.now()) {
            break;
        }
        started += usize::from(supervise(store, clock, runner, &key, Some(&deadline))?);
    }
    Ok(started)
}

pub fn manual(
    store: &Store,
    clock: &dyn Clock,
    runner: &dyn Runner,
    job_id: &str,
) -> io::Result<Run> {
    if !runner.available() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unattended model firing is disabled",
        ));
    }
    let lock = required_lock(store, clock.now())?;
    lock.config()?;
    let jobs = lock.checked_jobs()?;
    let job = jobs
        .iter()
        .find(|job| job.id == job_id)
        .ok_or_else(|| missing("unknown job"))?;
    if !job.enabled || job.paused || job.definition.kind == Kind::Webhook {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "job must be enabled",
        ));
    }
    let now = clock.now();
    if job.expires_ms.is_some_and(|expires| now > expires) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "one-shot expired",
        ));
    }
    let mut journal = Journal::read_at(&lock, clock)?;
    let key = if matches!(job.definition.schedule, Schedule::Once { .. }) {
        job.key()
    } else {
        Occurrence::manual(job_id, now)
    };
    if matches!(job.definition.schedule, Schedule::Once { .. }) && journal.get(&key).is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "one-shot already has a run",
        ));
    }
    let hash = job
        .approved_hash
        .as_deref()
        .ok_or_else(|| missing("job has no approval"))?;
    let mut pending = Run::new(job_id, &key, hash, now, false)?;
    pending.admit_manual();
    let run = journal.claim(&lock, pending)?;
    drop(lock);
    if run.state == State::Claimed {
        supervise(store, clock, runner, &key, None)?;
    }
    let lock = required_lock(store, clock.now())?;
    Ok(Journal::read_at(&lock, clock)?
        .get(&key)
        .cloned()
        .unwrap_or(run))
}

pub fn cancel(store: &Store, clock: &dyn Clock, run_id: &str) -> io::Result<()> {
    let now = clock.now();
    let lock = required_lock(store, now)?;
    let mut journal = Journal::read_at(&lock, clock)?;
    let mut run = journal
        .entries()
        .find(|run| run.run_id == run_id)
        .cloned()
        .ok_or_else(|| missing("unknown run"))?;
    if run.state.active() {
        let stopping = matches!(run.state, State::Running | State::Heartbeat)
            || (run.state == State::Claimed && session_started(&run));
        run.transition(State::Cancelled, now, Some("cancelled by user"));
        run.stopping = stopping;
        journal.record(&lock, run)?;
    }
    Ok(())
}

pub(crate) fn required_lock(store: &Store, now: i64) -> io::Result<Locked<'_>> {
    // Let a concurrent short transaction finish. An abandoned lease remains
    // busy until expiry and is never bypassed by a mutation.
    for _ in 0..40 {
        if let Some(lock) = store.lock(now)? {
            return Ok(lock);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        "dispatch store is busy",
    ))
}

fn supervise(
    store: &Store,
    clock: &dyn Clock,
    runner: &dyn Runner,
    key: &str,
    tick_deadline: Option<&Deadline>,
) -> io::Result<bool> {
    let now = clock.now();
    let lock = required_lock(store, now)?;
    let config = lock.config()?;
    let mut journal = Journal::read_at(&lock, clock)?;
    let Some(mut run) = journal
        .get(key)
        .filter(|r| r.state == State::Claimed)
        .cloned()
    else {
        return Ok(false);
    };
    if run.is_manual() != tick_deadline.is_none()
        || (tick_deadline.is_some() && !config.enabled)
        || tick_deadline.is_some_and(|deadline| deadline.expired(now))
    {
        return Ok(false);
    }
    let mut jobs = lock.checked_jobs()?;
    let Some(job) = jobs.iter_mut().find(|job| job.id == run.job_id) else {
        run.transition(State::Cancelled, now, Some("job was removed"));
        journal.record(&lock, run)?;
        return Ok(false);
    };
    if !job.enabled || job.paused {
        return Ok(false);
    }
    if tick_deadline.is_some()
        && job.definition.quiet == Quiet::Defer
        && let Some(hours) = config.quiet_hours
        && hours.contains(clock.local(now)?.minute())
    {
        return Ok(false);
    }
    if !runner.available() && job.definition.kind != Kind::Workflow {
        return Ok(false);
    }
    let run_deadline = Deadline::new(now, i64::from(job.timeout_minutes) * MINUTE_MS);
    let launch = match prepare(store, job, &run) {
        Ok(launch) => launch,
        Err(reason) => {
            run.transition(State::Paused, now, Some(reason));
            job.paused = true;
            lock.write_jobs(&jobs)?;
            journal.record(&lock, run)?;
            return Ok(false);
        }
    };

    // Mark the point of no return before spawn. A crash on either side of
    // the syscall leaves an ambiguous attempt that a restart must pause.
    run.transition(State::Running, now, None);
    run.session = launch.spec.resume.clone();
    journal.record(&lock, run.clone())?;
    let boundary = clock.now();
    let mut current_jobs = lock.checked_jobs()?;
    let Some(current) = current_jobs.iter_mut().find(|job| job.id == run.job_id) else {
        run.transition(State::Cancelled, boundary, Some("job was removed"));
        journal.record(&lock, run)?;
        return Ok(false);
    };
    if !current.enabled
        || current.paused
        || current.approved_hash.as_deref() != Some(&run.job_hash)
        || launch.verify_paths().is_err()
    {
        current.paused = true;
        lock.write_jobs(&current_jobs)?;
        run.transition(
            State::Paused,
            boundary,
            Some("launch approval or path identity changed"),
        );
        journal.record(&lock, run)?;
        return Ok(false);
    }
    if run_deadline.expired(boundary)
        || tick_deadline.is_some_and(|deadline| deadline.expired(boundary))
    {
        run.transition(
            State::TimedOut,
            boundary,
            Some("dispatch deadline reached before spawn"),
        );
        journal.record(&lock, run)?;
        return Ok(false);
    }
    let mut child = match runner.start(&run, &launch) {
        Ok(child) => ActiveChild(Some(child)),
        Err(_) => {
            run.transition(State::Failed, clock.now(), Some("child could not start"));
            journal.record(&lock, run)?;
            return Ok(false);
        }
    };
    run.pid = Some(child.child().pid());
    journal.record(&lock, run.clone())?;
    drop(lock);

    loop {
        let event = child.child().poll()?;
        let now = clock.now();
        let lock = required_lock(store, now)?;
        let mut journal = Journal::read_at(&lock, clock)?;
        let Some(latest) = journal.get(key).filter(|r| r.run_id == run.run_id) else {
            break;
        };
        if matches!(latest.state, State::Cancelled | State::TimedOut) && latest.stopping {
            drop(lock);
            child.child().stop_group()?;
            child.0.take();
            acknowledge_stop(store, clock, key, &run.run_id)?;
            break;
        }
        if !matches!(latest.state, State::Running | State::Heartbeat) {
            break;
        }
        if !matches!(event, Event::Done | Event::Failed)
            && (run_deadline.expired(now)
                || tick_deadline.is_some_and(|deadline| deadline.expired(now)))
        {
            run.transition(State::TimedOut, now, Some("dispatch deadline reached"));
            run.stopping = true;
            journal.record(&lock, run.clone())?;
            drop(lock);
            child.child().stop_group()?;
            child.0.take();
            acknowledge_stop(store, clock, key, &run.run_id)?;
            break;
        }
        match event {
            Event::Running => {
                if now.saturating_sub(run.at_ms) >= HEARTBEAT_MS {
                    run.transition(State::Heartbeat, now, None);
                    journal.record(&lock, run.clone())?;
                }
            }
            Event::Done | Event::Failed => {
                child.0.take();
                let (state, reason) = if matches!(event, Event::Done) {
                    (State::Done, None)
                } else {
                    (State::Failed, Some("child failed"))
                };
                run.transition(state, now, reason);
                journal.record(&lock, run)?;
                break;
            }
            Event::Ask(request) => {
                let verdict = tool_verdict(
                    &launch.policy,
                    &request.tool,
                    &request.input,
                    launch.spec.cwd.as_deref().unwrap_or(store.home()),
                    &request.hook,
                );
                if matches!(verdict, Verdict::Deny(_)) {
                    run.transition(State::Failed, now, Some("tool denied"));
                } else {
                    run.transition(State::Waiting, now, Some("waiting for a person"));
                    run.approval = Some(Approval::bind(&run, &request, &launch.policy)?);
                }
                journal.record(&lock, run)?;
                break;
            }
        }
        drop(lock);
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(true)
}

fn acknowledge_stop(store: &Store, clock: &dyn Clock, key: &str, run_id: &str) -> io::Result<()> {
    let now = clock.now();
    let lock = required_lock(store, now)?;
    let mut journal = Journal::read_at(&lock, clock)?;
    if let Some(mut run) = journal
        .get(key)
        .filter(|r| {
            r.run_id == run_id
                && matches!(r.state, State::Cancelled | State::TimedOut)
                && r.stopping
        })
        .cloned()
    {
        run.transition(run.state, now.max(run.at_ms), Some("child stopped"));
        run.pid = None;
        journal.record(&lock, run)?;
    }
    Ok(())
}

struct ActiveChild<'a>(Option<Box<dyn Child + 'a>>);

impl ActiveChild<'_> {
    fn child(&mut self) -> &mut dyn Child {
        self.0.as_deref_mut().expect("child is still running")
    }
}

impl Drop for ActiveChild<'_> {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_deref_mut() {
            let _ = child.stop_group();
        }
    }
}

fn session_started(run: &Run) -> bool {
    let Some(path) = &run.session else {
        return false;
    };
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= 16 * 1024 * 1024 => {
            !axio_core::session::history(path).is_ok_and(|entries| entries.is_empty())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        _ => true,
    }
}

fn prepare(store: &Store, job: &Job, run: &Run) -> Result<Launch, &'static str> {
    let launch = resolve_launch(store, job)?;
    let hash = launch.digest().map_err(|_| "job cannot be hashed")?;
    if job.approved_hash.as_deref() != Some(&hash) || run.job_hash != hash {
        return Err("job approval changed");
    }
    if job.definition.kind == Kind::Workflow {
        return Err("workflows piece unavailable");
    }
    Ok(launch)
}

pub(crate) fn resolve_launch(store: &Store, job: &Job) -> Result<Launch, &'static str> {
    let definition = &job.definition;
    if definition.kind == Kind::Webhook {
        return Err("webhooks are unavailable");
    }
    let home = store.home();
    let project = definition.project.as_deref();
    if let Some(root) = project {
        if !root.is_absolute()
            || !root.is_dir()
            || !root.canonicalize().is_ok_and(|path| path == root)
        {
            return Err("project directory is unavailable");
        }
        if Trust::load(home).decision(root) != Decision::Trusted {
            return Err("project trust is required");
        }
    }
    let config =
        Settings::load(home, project).map_err(|_| "dispatch policy could not be loaded")?;
    let mut policy = Permissions {
        mode: narrow_mode(match config.permissions.default_mode {
            Some(ref name) => Mode::parse(name).ok_or("unrecognized permission mode")?,
            None => Mode::Default,
        }),
        allow: parse_rules(&config.permissions.allow)?,
        deny: parse_rules(&config.permissions.deny)?,
    };
    if let Some(root) = project {
        policy.allow.extend(project_rules(home, root));
    }

    let resume = match &definition.session {
        Session::Continue(path) | Session::Companion(path) => {
            let sessions = home
                .join("sessions")
                .canonicalize()
                .map_err(|_| "session is unavailable")?;
            let path = path.canonicalize().map_err(|_| "session is unavailable")?;
            if !path.starts_with(sessions) || !path.is_file() {
                return Err("session is unavailable");
            }
            Some(path)
        }
        Session::New | Session::Fresh => None,
    };
    let cwd = project
        .unwrap_or(home)
        .canonicalize()
        .map_err(|_| "working directory is unavailable")?;
    let mut pins = vec![Pin::new(&cwd, true).map_err(|_| "working directory is unavailable")?];
    let mut capability_roots = vec![cwd.clone()];
    if let Some(path) = &resume {
        pins.push(Pin::new(path, false).map_err(|_| "session is unavailable")?);
        capability_roots.push(path.clone());
    }
    let task = if definition.kind == Kind::Workflow && definition.workflow.is_some() {
        String::new()
    } else {
        definition
            .prompt
            .clone()
            .filter(|p| !p.trim().is_empty())
            .ok_or("prompt is missing")?
    };
    // Shell, writes and subagents need a confinement contract before the
    // production adapter can offer them. They can otherwise edit this store.
    let tools = definition
        .tools
        .iter()
        .filter(|name| matches!(name.as_str(), "Read" | "Grep" | "Glob"))
        .cloned()
        .collect();
    Ok(Launch {
        spec: Spec {
            task,
            cwd: Some(cwd),
            model: Some(
                definition
                    .model
                    .clone()
                    .unwrap_or_else(|| axio_core::provider::DEFAULT_MODEL.into()),
            ),
            effort: config.effort,
            tools,
            resume,
            permissions: Some(perm_spec(&policy)),
            ..Spec::default()
        },
        policy,
        definition_digest: job.hash().map_err(|_| "job cannot be hashed")?,
        capability_roots,
        pins,
    })
}

fn parse_rules(rules: &[String]) -> Result<Vec<Rule>, &'static str> {
    rules
        .iter()
        .map(|rule| Rule::parse(rule).ok_or("invalid permission rule"))
        .collect()
}

pub fn narrow_mode(mode: Mode) -> Mode {
    if mode == Mode::Bypass {
        Mode::Default
    } else {
        mode
    }
}

pub fn tool_verdict(
    policy: &Permissions,
    tool: &str,
    input: &Value,
    cwd: &Path,
    hook: &hooks::Outcome,
) -> Verdict {
    let input = hook.updated_input.as_ref().unwrap_or(input);
    let verdict = policy.decide(tool, input, cwd);
    if matches!(verdict, Verdict::Deny(_)) {
        return verdict;
    }
    if let Some(reason) = hook.block.as_ref().or(hook.stop.as_ref()) {
        return Verdict::Deny(reason.clone());
    }
    match &hook.permission {
        Some(hooks::Permission::Deny(reason)) => Verdict::Deny(reason.clone()),
        Some(hooks::Permission::Ask(question)) => Verdict::Ask {
            question: question.clone(),
            rule: None,
        },
        Some(hooks::Permission::Allow) | None => verdict,
    }
}

pub struct ToolRequest {
    pub session: String,
    pub call_id: String,
    pub attempt: u32,
    pub tool: String,
    pub input: Value,
    pub hook: hooks::Outcome,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    pub digest: String,
}

impl Approval {
    pub fn bind(run: &Run, request: &ToolRequest, policy: &Permissions) -> io::Result<Self> {
        let input = request
            .hook
            .updated_input
            .as_ref()
            .unwrap_or(&request.input);
        let digest = crate::sha256(&(
            &run.run_id,
            &run.job_hash,
            &request.session,
            &request.call_id,
            request.attempt,
            &request.tool,
            input,
            perm_spec(policy),
        ))?;
        Ok(Self { digest })
    }

    pub fn matches(
        &self,
        run: &Run,
        request: &ToolRequest,
        policy: &Permissions,
    ) -> io::Result<bool> {
        Ok(*self == Self::bind(run, request, policy)?)
    }
}

fn missing(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixture::Home,
        job::{Definition, Job},
        store::Config,
        time::{MINUTE_MS, Schedule, tests::FakeClock},
    };
    use std::cell::{Cell, RefCell};

    struct Fake<'a> {
        starts: Cell<usize>,
        stops: Cell<usize>,
        stuck: bool,
        on_poll: RefCell<Option<Box<dyn FnOnce() -> Event + 'a>>>,
    }

    impl Fake<'_> {
        fn new() -> Self {
            Self {
                starts: Cell::new(0),
                stops: Cell::new(0),
                stuck: false,
                on_poll: RefCell::new(None),
            }
        }
    }

    impl Runner for Fake<'_> {
        fn available(&self) -> bool {
            true
        }

        fn start(&self, _: &Run, launch: &Launch) -> io::Result<Box<dyn Child + '_>> {
            assert!(!launch.spec.tools.iter().any(|tool| matches!(
                tool.as_str(),
                "Bash" | "Write" | "Edit" | "Agent" | "Schedule"
            )));
            self.starts.set(self.starts.get() + 1);
            Ok(Box::new(FakeChild(self)))
        }
    }

    struct FakeChild<'a, 'b>(&'a Fake<'b>);

    impl Child for FakeChild<'_, '_> {
        fn pid(&self) -> u32 {
            42
        }

        fn poll(&mut self) -> io::Result<Event> {
            let default = if self.0.stuck {
                Event::Running
            } else {
                Event::Done
            };
            Ok(self
                .0
                .on_poll
                .borrow_mut()
                .take()
                .map_or(default, |callback| callback()))
        }

        fn stop_group(&mut self) -> io::Result<()> {
            self.0.stops.set(self.0.stops.get() + 1);
            Ok(())
        }
    }

    fn clock(now: i64) -> FakeClock {
        FakeClock {
            now,
            initial_offset: 0,
            change: None,
        }
    }

    fn put(store: &Store, schedule: Schedule, enabled: bool) -> Job {
        let lock = store.lock(0).unwrap().unwrap();
        let mut config = Config::default();
        config.enabled = enabled;
        lock.write_config(&config).unwrap();
        let mut job = Job::new(Definition::prompt("fixture".into(), schedule), &clock(0)).unwrap();
        drop(lock);
        approve_fixture(store, &mut job);
        job
    }

    fn approve_fixture(store: &Store, job: &mut Job) {
        let lock = store.lock(0).unwrap().unwrap();
        let digest = resolve_launch(store, job).unwrap().digest().unwrap();
        let mut jobs = [job.clone()];
        lock.write_approval(&mut jobs, 0, digest).unwrap();
        let [approved] = jobs;
        *job = approved;
    }

    fn scheduled_fixture(job: &Job, now: i64) -> Run {
        let mut run = Run::new(
            &job.id,
            &job.key(),
            job.approved_hash.as_deref().unwrap(),
            now,
            false,
        )
        .unwrap();
        run.admit_scheduled(job.slot());
        run
    }

    fn runs(store: &Store) -> Vec<Run> {
        store.lock(0).unwrap().unwrap().runs().unwrap()
    }

    fn terminal_run_fixture(lock: &Locked<'_>, mut run: Run) {
        lock.append(&run).unwrap();
        run.transition(State::Running, run.at_ms, None);
        lock.append(&run).unwrap();
        run.pid = Some(42);
        lock.append(&run).unwrap();
        run.transition(State::Done, run.at_ms, None);
        lock.append(&run).unwrap();
    }

    #[test]
    fn journal_quarantines_terminal_history_with_unrecognized_approval() {
        let home = Home::new();
        let store = Store::new(&home.0);
        let job = put(&store, Schedule::Once { at_ms: 1 }, true);
        let lock = store.lock(1).unwrap().unwrap();
        let mut row = scheduled_fixture(&job, 1);
        row.job_hash = "unrecognized fixture approval".into();
        terminal_run_fixture(&lock, row);
        assert!(Journal::read_at(&lock, &clock(1)).is_err());
        assert!(store.root.join("quarantine/runs.jsonl/original").is_file());
    }

    #[test]
    fn journal_recomputes_a_civil_due_in_a_terminal_history() {
        let home = Home::new();
        let store = Store::new(&home.0);
        let job = put(&store, Schedule::Daily { minute: 60 }, true);
        let lock = store.lock(1).unwrap().unwrap();
        let mut row = scheduled_fixture(&job, 1);
        let early = crate::time::Slot {
            due_ms: 1,
            date: job.slot().date,
        };
        row.admit_scheduled(early);
        terminal_run_fixture(&lock, row);
        assert!(Journal::read_at(&lock, &clock(1)).is_err());
        assert!(store.root.join("quarantine/runs.jsonl/original").is_file());
    }

    #[test]
    fn journal_keeps_valid_completed_runs_when_their_job_changes_or_is_removed() {
        let home = Home::new();
        let store = Store::new(&home.0);
        let mut job = put(&store, Schedule::Once { at_ms: 1 }, true);
        let lock = store.lock(1).unwrap().unwrap();
        terminal_run_fixture(&lock, scheduled_fixture(&job, 1));
        drop(lock);

        job.definition.prompt = Some("new approved fixture".into());
        approve_fixture(&store, &mut job);
        let lock = store.lock(2).unwrap().unwrap();
        let latest = Journal::read_at(&lock, &clock(2)).unwrap();
        assert_eq!(latest.get(&job.key()).unwrap().state, State::Done);
        lock.write_jobs(&[]).unwrap();
        let latest = Journal::read_at(&lock, &clock(2)).unwrap();
        assert_eq!(latest.get(&job.key()).unwrap().state, State::Done);
    }

    #[test]
    fn interval_slot_is_not_admissible_before_its_scheduled_time() {
        let home = Home::new();
        let store = Store::new(&home.0);
        let job = put(&store, Schedule::Every { minutes: 15 }, true);
        let lock = store.lock(1).unwrap().unwrap();
        let run = scheduled_fixture(&job, 1);
        lock.append(&run).unwrap();
        assert!(Journal::read_at(&lock, &clock(1)).is_err());
        assert!(store.root.join("quarantine/runs.jsonl/original").is_file());
        let raw: Value =
            serde_json::from_slice(&fs::read(store.root.join("jobs.json")).unwrap()).unwrap();
        assert_eq!(raw["jobs"][0]["paused"], true);
    }

    #[test]
    fn launch_pin_detects_project_replacement_before_start() {
        struct SwappingClock<'a> {
            store: &'a Store,
            project: &'a Path,
            swapped: Cell<bool>,
        }
        impl Clock for SwappingClock<'_> {
            fn now(&self) -> i64 {
                if !self.swapped.get()
                    && self.store.runs().is_ok_and(|rows| {
                        rows.last().is_some_and(|row| row.state == State::Running)
                    })
                {
                    fs::rename(self.project, self.store.home().join("original-project")).unwrap();
                    fs::create_dir(self.project).unwrap();
                    self.swapped.set(true);
                }
                1
            }

            fn local(&self, ms: i64) -> io::Result<crate::time::Civil> {
                crate::time::Civil::from_ms(ms)
            }
        }

        let home = Home::new();
        let store = Store::new(&home.0);
        let mut job = put(&store, Schedule::Once { at_ms: 1 }, true);
        let project = home.0.join("project");
        fs::create_dir(&project).unwrap();
        let project = project.canonicalize().unwrap();
        Trust::load(&home.0)
            .record(&home.0, &project, true)
            .unwrap();
        job.definition.project = Some(project.clone());
        approve_fixture(&store, &mut job);

        let clock = SwappingClock {
            store: &store,
            project: &project,
            swapped: Cell::new(false),
        };
        let fake = Fake::new();
        assert_eq!(tick(&store, &clock, &fake).unwrap(), 0);
        assert!(clock.swapped.get());
        assert_eq!(fake.starts.get(), 0);
        assert!(store.jobs().unwrap()[0].paused);
        assert_eq!(runs(&store).last().unwrap().state, State::Paused);
    }

    #[test]
    fn unowned_jobs_stay_paused_without_a_cli_generation() {
        for enabled in [false, true] {
            let home = Home::new();
            let store = Store::new(&home.0);
            fs::create_dir(&store.root).unwrap();
            if enabled {
                fs::write(
                    store.root.join("config.json"),
                    br#"{"version":1,"enabled":true}"#,
                )
                .unwrap();
            }
            let mut requested = Job::new(
                Definition::prompt("imported fixture".into(), Schedule::Once { at_ms: 1 }),
                &clock(0),
            )
            .unwrap();
            let disabled = Job::new(
                Definition::prompt("disabled fixture".into(), Schedule::Once { at_ms: 1 }),
                &clock(0),
            )
            .unwrap();
            requested.enabled = true;
            let doc = serde_json::json!({"version":1,"jobs":[requested, disabled]});
            fs::write(
                store.root.join("jobs.json"),
                serde_json::to_vec(&doc).unwrap(),
            )
            .unwrap();

            let fake = Fake::new();
            assert_eq!(tick(&store, &clock(1), &fake).unwrap(), 0);
            assert_eq!(fake.starts.get(), 0);
            let jobs = store.jobs().unwrap();
            assert_eq!(jobs.len(), 2);
            assert!(
                jobs.iter().all(|job| job.paused && !job.enabled),
                "master enabled: {enabled}"
            );
            assert!(!store.root.join("runs.jsonl").exists());
            assert!(!store.root.join("jobs.seal.json").exists());
        }
    }

    #[test]
    fn externally_rewritten_jobs_pause_even_with_the_same_definition() {
        let home = Home::new();
        let store = Store::new(&home.0);
        put(&store, Schedule::Once { at_ms: 1 }, true);
        let path = store.root.join("jobs.json");
        let bytes = fs::read(&path).unwrap();
        fs::write(&path, [bytes, vec![b'\n']].concat()).unwrap();
        let fake = Fake::new();
        tick(&store, &clock(1), &fake).unwrap();
        assert!(store.jobs().unwrap()[0].paused);
        assert_eq!(fake.starts.get(), 0);
    }

    #[test]
    fn changed_effective_effort_pauses_an_approved_job() {
        let home = Home::new();
        let store = Store::new(&home.0);
        put(&store, Schedule::Once { at_ms: 1 }, true);
        fs::write(home.0.join("settings.json"), br#"{"effort":"high"}"#).unwrap();
        let fake = Fake::new();
        tick(&store, &clock(1), &fake).unwrap();
        assert!(store.jobs().unwrap()[0].paused);
        assert_eq!(fake.starts.get(), 0);
    }

    struct Advancing(Cell<i64>);
    impl Clock for Advancing {
        fn now(&self) -> i64 {
            self.0.get()
        }
        fn local(&self, ms: i64) -> io::Result<crate::time::Civil> {
            crate::time::Civil::from_ms(ms)
        }
    }

    #[test]
    fn stuck_child_stops_at_tick_deadline() {
        let home = Home::new();
        let store = Store::new(&home.0);
        put(&store, Schedule::Once { at_ms: 1 }, true);
        let clock = Advancing(Cell::new(1));
        let fake = Fake {
            stuck: true,
            ..Fake::new()
        };
        *fake.on_poll.borrow_mut() = Some(Box::new(|| {
            clock.0.set(3 * 60 * MINUTE_MS);
            Event::Running
        }));
        tick(&store, &clock, &fake).unwrap();
        assert_eq!(fake.stops.get(), 1);
        assert_eq!(
            serde_json::to_value(runs(&store).last().unwrap()).unwrap()["state"],
            "timed_out"
        );
    }

    #[test]
    fn manual_child_stops_at_the_configured_run_deadline() {
        let home = Home::new();
        let store = Store::new(&home.0);
        let mut job = put(&store, Schedule::Every { minutes: 15 }, true);
        job.timeout_minutes = 1;
        approve_fixture(&store, &mut job);
        let clock = Advancing(Cell::new(1));
        let fake = Fake {
            stuck: true,
            ..Fake::new()
        };
        *fake.on_poll.borrow_mut() = Some(Box::new(|| {
            clock.0.set(1 + MINUTE_MS);
            Event::Running
        }));
        let run = manual(&store, &clock, &fake, &job.id).unwrap();
        assert_eq!((run.state, fake.stops.get()), (State::TimedOut, 1));
    }

    #[test]
    fn fresh_and_disabled_ticks_never_claim_even_with_project_opt_in() {
        let home = Home::new();
        let store = Store::new(&home.0);
        let fake = Fake::new();
        assert_eq!(tick(&store, &clock(1), &fake).unwrap(), 0);
        assert!(!store.root.exists());
        let mut job = put(&store, Schedule::Once { at_ms: 1 }, false);
        let project = home.0.join("project");
        fs::create_dir_all(project.join(".axio")).unwrap();
        fs::write(project.join(".axio/settings.json"), br#"{"enabled":true}"#).unwrap();
        job.definition.project = Some(project);
        store.lock(0).unwrap().unwrap().write_jobs(&[job]).unwrap();
        assert_eq!(tick(&store, &clock(1), &fake).unwrap(), 0);
        assert!(runs(&store).is_empty());
        assert_eq!(fake.starts.get(), 0);
    }

    #[test]
    fn firing_gate_never_claims_due_jobs() {
        let home = Home::new();
        let store = Store::new(&home.0);
        put(&store, Schedule::Once { at_ms: 1 }, true);
        assert_eq!(tick(&store, &clock(1), &UnattendedModelGate).unwrap(), 0);
        assert!(runs(&store).is_empty());
    }

    #[test]
    fn flushed_claim_is_recovered_and_a_start_marker_is_never_replayed() {
        for started in [false, true] {
            let home = Home::new();
            let store = Store::new(&home.0);
            let job = put(&store, Schedule::Once { at_ms: 1 }, true);
            let lock = store.lock(1).unwrap().unwrap();
            let mut run = scheduled_fixture(&job, 1);
            lock.append(&run).unwrap();
            if started {
                run.transition(State::Running, 1, None);
                lock.append(&run).unwrap();
            }
            drop(lock);
            let fake = Fake::new();
            let now = LEASE_MS + 2;
            tick(&store, &clock(now), &fake).unwrap();
            tick(&store, &clock(now + 1), &fake).unwrap();
            assert_eq!(fake.starts.get(), usize::from(!started));
            assert_eq!(
                runs(&store).last().unwrap().state,
                if started { State::Paused } else { State::Done }
            );
        }
    }

    #[test]
    fn a_claim_with_a_message_and_a_stale_heartbeat_pause_without_firing() {
        for heartbeat in [false, true] {
            let home = Home::new();
            let store = Store::new(&home.0);
            let job = put(&store, Schedule::Once { at_ms: 1 }, true);
            let mut run = scheduled_fixture(&job, 1);
            if heartbeat {
                let lock = store.lock(1).unwrap().unwrap();
                lock.append(&run).unwrap();
                run.transition(State::Running, 1, None);
                lock.append(&run).unwrap();
                run.pid = Some(42);
                lock.append(&run).unwrap();
                run.transition(State::Heartbeat, 1, None);
            } else {
                let mut session =
                    axio_core::session::Session::create(&home.0.join("sessions"), &home.0).unwrap();
                session
                    .append(&axio_core::message::Message::User {
                        content: vec![axio_core::message::Block::Text {
                            text: "fixture".into(),
                        }],
                    })
                    .unwrap();
                run.session = Some(session.path.clone());
            }
            store.lock(1).unwrap().unwrap().append(&run).unwrap();
            let fake = Fake::new();
            tick(&store, &clock(LEASE_MS + 2), &fake).unwrap();
            assert_eq!(fake.starts.get(), 0);
            assert_eq!(runs(&store).last().unwrap().state, State::Paused);
            assert!(store.jobs().unwrap()[0].paused);
        }
    }

    #[test]
    fn cancellation_before_spawn_and_during_wait_reaches_the_group_once() {
        for before in [false, true] {
            let home = Home::new();
            let store = Store::new(&home.0);
            let job = put(&store, Schedule::Once { at_ms: 1 }, true);
            let lock = store.lock(1).unwrap().unwrap();
            let run = scheduled_fixture(&job, 1);
            lock.append(&run).unwrap();
            drop(lock);
            let fake = Fake::new();
            if before {
                cancel(&store, &clock(2), &run.run_id).unwrap();
            } else {
                *fake.on_poll.borrow_mut() = Some(Box::new(|| {
                    cancel(&store, &clock(2), &run.run_id).unwrap();
                    Event::Running
                }));
            }
            tick(&store, &clock(2), &fake).unwrap();
            assert_eq!(fake.starts.get(), usize::from(!before));
            assert_eq!(fake.stops.get(), usize::from(!before));
            assert_eq!(runs(&store).last().unwrap().state, State::Cancelled);
        }
    }

    #[test]
    fn waiting_cannot_be_granted_by_restart_and_approval_binds_job_and_input() {
        let home = Home::new();
        let store = Store::new(&home.0);
        let job = put(&store, Schedule::Once { at_ms: 1 }, true);
        let fake = Fake::new();
        let request = ToolRequest {
            session: "session".into(),
            call_id: "tool-1".into(),
            attempt: 1,
            tool: "Bash".into(),
            input: serde_json::json!({"command":"fixture"}),
            hook: hooks::Outcome::default(),
        };
        let bound = Run::new(&job.id, &job.key(), &job.hash().unwrap(), 1, false).unwrap();
        let policy = Permissions::default();
        let approval = Approval::bind(&bound, &request, &policy).unwrap();
        assert!(approval.matches(&bound, &request, &policy).unwrap());
        let mut other = bound.clone();
        other.job_hash.push('x');
        assert!(!approval.matches(&other, &request, &policy).unwrap());
        let mut request = request;
        request.input = serde_json::json!({"command":"different"});
        assert!(!approval.matches(&bound, &request, &policy).unwrap());
        *fake.on_poll.borrow_mut() = Some(Box::new(|| Event::Ask(Box::new(request))));
        tick(&store, &clock(1), &fake).unwrap();
        tick(&store, &clock(2), &fake).unwrap();
        assert_eq!(fake.starts.get(), 1);
        assert_eq!(fake.stops.get(), 1);
        let history = runs(&store);
        assert_eq!(history.last().unwrap().state, State::Waiting);
        assert!(history.last().unwrap().approval.is_some());
        assert!(
            !serde_json::to_string(&history)
                .unwrap()
                .contains("different")
        );
    }

    #[test]
    fn manual_repeats_leave_the_next_slot_and_one_shot_is_not_replayed() {
        for schedule in [
            Schedule::Every { minutes: 15 },
            Schedule::Once {
                at_ms: 15 * MINUTE_MS,
            },
        ] {
            let home = Home::new();
            let store = Store::new(&home.0);
            let once = matches!(schedule, Schedule::Once { .. });
            let job = put(&store, schedule, true);
            let fake = Fake::new();
            manual(&store, &clock(1), &fake, &job.id).unwrap();
            let lock = store.lock(2).unwrap().unwrap();
            assert_eq!(lock.jobs().unwrap()[0].next_due_ms, job.next_due_ms);
            drop(lock);
            tick(&store, &clock(job.next_due_ms), &fake).unwrap();
            assert_eq!(fake.starts.get(), if once { 1 } else { 2 });
        }
    }

    #[test]
    fn stale_job_hash_and_removed_trust_pause_before_start() {
        let home = Home::new();
        let store = Store::new(&home.0);
        let mut job = put(&store, Schedule::Once { at_ms: 1 }, true);
        let fake = Fake::new();
        job.definition.prompt = Some("changed".into());
        store
            .lock(0)
            .unwrap()
            .unwrap()
            .write_jobs(&[job.clone()])
            .unwrap();
        tick(&store, &clock(1), &fake).unwrap();
        assert_eq!(
            runs(&store).last().unwrap().reason.as_deref(),
            Some("job approval changed")
        );
        job = Job::new(
            Definition::prompt("next fixture".into(), Schedule::Once { at_ms: 2 }),
            &clock(0),
        )
        .unwrap();
        let project = home.0.join("project");
        fs::create_dir(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let mut trust = Trust::load(&home.0);
        trust.record(&home.0, &project, true).unwrap();
        job.definition.project = Some(project.clone());
        approve_fixture(&store, &mut job);
        trust.record(&home.0, &project, false).unwrap();
        store.lock(0).unwrap().unwrap().write_jobs(&[job]).unwrap();
        tick(&store, &clock(2), &fake).unwrap();
        assert_eq!(
            runs(&store).last().unwrap().reason.as_deref(),
            Some("project trust is required")
        );
        assert_eq!(fake.starts.get(), 0);
    }

    #[test]
    fn hook_allow_still_asks_and_deny_rules_win() {
        let mut policy = Permissions {
            mode: narrow_mode(Mode::Bypass),
            ..Permissions::default()
        };
        assert_eq!(policy.mode, Mode::Default);
        let hook = hooks::Outcome {
            permission: Some(hooks::Permission::Allow),
            ..Default::default()
        };
        let input = serde_json::json!({"command":"fixture"});
        assert!(matches!(
            tool_verdict(&policy, "Bash", &input, Path::new("."), &hook),
            Verdict::Ask { .. }
        ));
        policy.deny.push(Rule::parse("Bash").unwrap());
        assert!(matches!(
            tool_verdict(&policy, "Bash", &input, Path::new("."), &hook),
            Verdict::Deny(_)
        ));
    }
    #[test]
    fn cancellation_reserves_the_job_until_the_child_stops() {
        let home = Home::new();
        let store = Store::new(&home.0);
        let job = put(&store, Schedule::Every { minutes: 15 }, true);
        let clock = Advancing(Cell::new(job.next_due_ms));
        let other = Fake::new();
        let fake = Fake::new();
        *fake.on_poll.borrow_mut() = Some(Box::new(|| {
            let active = runs(&store).last().unwrap().run_id.clone();
            let next = job.next_due_ms + 15 * MINUTE_MS;
            clock.0.set(next);
            cancel(&store, &clock, &active).unwrap();
            tick(&store, &clock, &other).unwrap();
            assert_eq!(other.starts.get(), 0);
            Event::Running
        }));
        tick(&store, &clock, &fake).unwrap();
        assert_eq!(fake.stops.get(), 1);
        let history = runs(&store);
        assert!(history.iter().any(|row| row.state == State::Missed));
        assert_eq!(history.last().unwrap().state, State::Cancelled);
        assert!(history.last().unwrap().pid.is_none());
    }

    #[test]
    fn missing_workflow_driver_records_the_unstarted_claim_with_firing_off() {
        let home = Home::new();
        let store = Store::new(&home.0);
        let mut job = put(&store, Schedule::Once { at_ms: 1 }, true);
        job.definition.kind = Kind::Workflow;
        job.definition.prompt = None;
        job.definition.workflow = Some(crate::job::Workflow {
            name: "fixture".into(),
            hash: "fixture-hash".into(),
        });
        approve_fixture(&store, &mut job);
        store.lock(0).unwrap().unwrap().write_jobs(&[job]).unwrap();
        tick(&store, &clock(1), &UnattendedModelGate).unwrap();
        let history = runs(&store);
        assert_eq!(history[0].state, State::Claimed);
        assert_eq!(history[1].state, State::Paused);
        assert_eq!(
            history[1].reason.as_deref(),
            Some("workflows piece unavailable")
        );
    }

    #[test]
    fn resume_does_not_implicitly_approve_a_new_default_model() {
        let home = Home::new();
        let store = Store::new(&home.0);
        let job = put(&store, Schedule::Once { at_ms: 1 }, true);
        let run = scheduled_fixture(&job, 1);
        let before = prepare(&store, &job, &run).unwrap().spec.model;
        fs::write(
            home.0.join("settings.json"),
            br#"{"model":"changed-default"}"#,
        )
        .unwrap();
        assert_eq!(prepare(&store, &job, &run).unwrap().spec.model, before);
    }

    #[test]
    fn tick_applies_catchup_expiry_and_quiet_hours() {
        for (schedule, now, grace, final_state, starts) in [
            (
                Schedule::Every { minutes: 15 },
                90 * MINUTE_MS,
                Some(80 * MINUTE_MS),
                State::Done,
                1,
            ),
            (
                Schedule::Every { minutes: 15 },
                90 * MINUTE_MS,
                None,
                State::Missed,
                0,
            ),
            (
                Schedule::Once { at_ms: 1 },
                121 * MINUTE_MS,
                None,
                State::Expired,
                0,
            ),
        ] {
            let home = Home::new();
            let store = Store::new(&home.0);
            let mut job = put(&store, schedule, true);
            if let Some(grace) = grace {
                job.grace_ms = grace;
            }
            job.definition.quiet = Quiet::Defer;
            approve_fixture(&store, &mut job);
            let lock = store.lock(0).unwrap().unwrap();
            lock.write_jobs(&[job]).unwrap();
            let mut config = lock.config().unwrap();
            config.quiet_hours = Some(crate::store::QuietHours {
                start_minute: 0,
                end_minute: 90,
            });
            lock.write_config(&config).unwrap();
            drop(lock);
            let fake = Fake::new();
            tick(&store, &clock(16 * MINUTE_MS), &fake).unwrap();
            assert!(runs(&store).is_empty());
            tick(&store, &clock(now), &fake).unwrap();
            assert_eq!(fake.starts.get(), starts);
            let history = runs(&store);
            assert_eq!(history.last().unwrap().state, final_state);
            if final_state == State::Done {
                assert!(history.last().unwrap().late);
            }
        }
    }
}
