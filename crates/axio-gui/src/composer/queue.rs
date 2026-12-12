//! Prompts behind a running turn: a pure state machine. Its inputs are the
//! person's actions and the turn's events; its outputs are [`Effect`]s the
//! host carries out (send, stop, wake the turn for steering, advance to the
//! next thread) and notices it shows.
//!
//! Every send gets a fresh [`Ticket`], and turn events name the ticket they
//! belong to, so a late or repeated event (a second `Finished`, a `Running`
//! after a stop) matches nothing and changes nothing.

use super::Outgoing;
use std::collections::VecDeque;

/// The most prompts a thread queues. Steering text a stopped turn never
/// read goes back to the queue even past this, so no typed text is lost.
pub const LIMIT: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ticket(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ItemId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: ItemId,
    pub prompt: Outgoing,
    /// Sent with Ctrl/Cmd+Enter: once the turn acknowledges it, the window
    /// moves on to the next thread that needs attention.
    pub advance: bool,
    /// Asked to go now: it waits only for the running turn to stop.
    pub now: bool,
    /// Why the last attempt to send it was refused, shown beside it.
    pub failed: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// Enter: send now when nothing runs, otherwise queue at the back.
    Submit(Outgoing),
    /// Stop the running turn, then send this before the rest of the queue.
    SendNow(Outgoing),
    /// The same for a prompt already queued.
    SendQueuedNow(ItemId),
    /// Ctrl/Cmd+Enter: send now, and advance once the turn acknowledges.
    SubmitAndAdvance(Outgoing),
    /// Give the running turn more input at its next step, when it can take
    /// it; otherwise the prompt is queued and the notice says why.
    Steer(Outgoing),
    Stop,
    /// Lift a hold (after a stop or a failure) and send the next prompt.
    Resume,
    Edit(ItemId, Outgoing),
    Remove(ItemId),
    /// Move a queued prompt to this position, clamped to the queue.
    Move(ItemId, usize),
    /// The turn for this ticket started; `steer` is its capability to take
    /// input while it runs.
    Running {
        ticket: Ticket,
        steer: bool,
    },
    Stopped {
        ticket: Ticket,
    },
    Finished {
        ticket: Ticket,
    },
    Failed {
        ticket: Ticket,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Send {
        ticket: Ticket,
        id: ItemId,
        prompt: Outgoing,
    },
    Stop {
        ticket: Ticket,
    },
    /// Steering text is waiting in [`Queue::take_steers`]; wake the turn.
    Wake {
        ticket: Ticket,
    },
    /// Move to the next thread that needs attention.
    Advance,
    Notice(Notice),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// Steering was asked for but the prompt was queued instead.
    Queued(SteerRefusal),
    /// Nothing was running, so the steering text started a turn.
    SteerSent,
    /// The queue is full; the prompt stays in the composer.
    Full,
    /// The queue waits for [`Input::Resume`].
    Held(Hold),
    /// Steering text the turn never read went back to the queue's front.
    SteersReturned(usize),
    /// The prompt named is no longer queued.
    Gone(ItemId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SteerRefusal {
    /// The agent can't take input while a turn runs.
    Unsupported,
    /// The turn was sent but has not started yet.
    NotStarted,
    /// The turn is stopping.
    Stopping,
    /// Only text reaches a running turn.
    Attachments,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hold {
    Stopped,
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Turn {
    #[default]
    Idle,
    /// Sent, not yet acknowledged.
    Sending {
        ticket: Ticket,
        item: Item,
    },
    Running {
        ticket: Ticket,
        steer: bool,
    },
    /// A stop was asked for. `unacked` is the prompt if the turn had not
    /// acknowledged it yet: it goes back to the queue unless it starts.
    Stopping {
        ticket: Ticket,
        unacked: Option<Item>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Stopped,
    Finished,
    Failed,
}

#[derive(Debug, Default)]
pub struct Queue {
    items: VecDeque<Item>,
    turn: Turn,
    held: Option<Hold>,
    steers: Vec<Outgoing>,
    /// The send that advances once acknowledged.
    advance: Option<Ticket>,
    next: u64,
}

impl Queue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.items.iter()
    }

    pub fn turn(&self) -> &Turn {
        &self.turn
    }

    pub fn held(&self) -> Option<&Hold> {
        self.held.as_ref()
    }

    /// The turn's steering text, for `FrontEnd::take_steered`. Only the live
    /// ticket gets it; what it takes is delivered and never returned.
    pub fn take_steers(&mut self, ticket: Ticket) -> Vec<String> {
        if self.live() == Some(ticket) {
            self.steers.drain(..).map(|s| s.text).collect()
        } else {
            Vec::new()
        }
    }

    pub fn input(&mut self, input: Input) -> Vec<Effect> {
        let mut out = Vec::new();
        match input {
            Input::Submit(prompt) => self.submit(prompt, &mut out),
            Input::SendNow(prompt) => self.send_now(prompt, false, &mut out),
            Input::SubmitAndAdvance(prompt) => self.send_now(prompt, true, &mut out),
            Input::SendQueuedNow(id) => {
                if let Some(at) = self.position(id, &mut out) {
                    let item = self.items.remove(at).unwrap();
                    self.go_now(item, &mut out);
                }
            }
            Input::Steer(prompt) => self.steer(prompt, &mut out),
            Input::Stop => match std::mem::take(&mut self.turn) {
                Turn::Sending { ticket, item } => {
                    out.push(Effect::Stop { ticket });
                    self.turn = Turn::Stopping {
                        ticket,
                        unacked: Some(item),
                    };
                }
                Turn::Running { ticket, .. } => {
                    out.push(Effect::Stop { ticket });
                    self.turn = Turn::Stopping {
                        ticket,
                        unacked: None,
                    };
                }
                // Already stopping, or nothing to stop.
                turn => self.turn = turn,
            },
            Input::Resume => {
                self.held = None;
                if self.turn == Turn::Idle {
                    self.send_front(&mut out);
                }
            }
            Input::Edit(id, prompt) => {
                if let Some(at) = self.position(id, &mut out) {
                    self.items[at].prompt = prompt;
                    self.items[at].failed = None;
                }
            }
            Input::Remove(id) => {
                if let Some(at) = self.position(id, &mut out) {
                    self.items.remove(at);
                }
            }
            Input::Move(id, to) => {
                if let Some(at) = self.position(id, &mut out) {
                    let item = self.items.remove(at).unwrap();
                    self.items.insert(to.min(self.items.len()), item);
                }
            }
            Input::Running { ticket, steer } => {
                if matches!(&self.turn, Turn::Sending { ticket: sent, .. } if *sent == ticket) {
                    self.turn = Turn::Running { ticket, steer };
                    if self.advance.take() == Some(ticket) {
                        out.push(Effect::Advance);
                    }
                } else if let Turn::Stopping {
                    ticket: sent,
                    unacked,
                } = &mut self.turn
                    && *sent == ticket
                {
                    // It started after all: the stop still applies, and a
                    // stopped send does not move the window on.
                    *unacked = None;
                    self.advance = None;
                }
            }
            Input::Stopped { ticket } => self.ended(ticket, End::Stopped, None, &mut out),
            Input::Finished { ticket } => self.ended(ticket, End::Finished, None, &mut out),
            Input::Failed { ticket, reason } => {
                self.ended(ticket, End::Failed, Some(reason), &mut out)
            }
        }
        out
    }

    fn submit(&mut self, prompt: Outgoing, out: &mut Vec<Effect>) {
        // While held, a new prompt joins the back rather than jump the
        // prompts waiting for Resume.
        if self.turn == Turn::Idle && (self.held.is_none() || self.items.is_empty()) {
            self.held = None;
            let item = self.item(prompt, false);
            self.send(item, out);
        } else if self.items.len() >= LIMIT {
            out.push(Effect::Notice(Notice::Full));
        } else {
            let item = self.item(prompt, false);
            self.items.push_back(item);
        }
    }

    fn send_now(&mut self, prompt: Outgoing, advance: bool, out: &mut Vec<Effect>) {
        if self.turn != Turn::Idle && self.items.len() >= LIMIT {
            out.push(Effect::Notice(Notice::Full));
            return;
        }
        let item = self.item(prompt, advance);
        self.go_now(item, out);
    }

    /// Send `item` as soon as the running turn stops; an explicit send
    /// while idle also lifts a hold.
    fn go_now(&mut self, mut item: Item, out: &mut Vec<Effect>) {
        match std::mem::take(&mut self.turn) {
            Turn::Idle => {
                self.held = None;
                self.send(item, out)
            }
            turn => {
                let (ticket, unacked) = match turn {
                    Turn::Sending { ticket, item } => {
                        out.push(Effect::Stop { ticket });
                        (ticket, Some(item))
                    }
                    Turn::Running { ticket, .. } => {
                        out.push(Effect::Stop { ticket });
                        (ticket, None)
                    }
                    Turn::Stopping { ticket, unacked } => (ticket, unacked),
                    Turn::Idle => unreachable!(),
                };
                self.turn = Turn::Stopping { ticket, unacked };
                item.now = true;
                let at = self.items.iter().take_while(|item| item.now).count();
                self.items.insert(at, item);
            }
        }
    }

    fn steer(&mut self, prompt: Outgoing, out: &mut Vec<Effect>) {
        let refusal = match &self.turn {
            Turn::Idle => {
                out.push(Effect::Notice(Notice::SteerSent));
                return self.submit(prompt, out);
            }
            Turn::Sending { .. } => SteerRefusal::NotStarted,
            Turn::Stopping { .. } => SteerRefusal::Stopping,
            Turn::Running { steer: false, .. } => SteerRefusal::Unsupported,
            Turn::Running { .. } if !prompt.attachments.is_empty() => SteerRefusal::Attachments,
            Turn::Running { ticket, .. } => {
                out.push(Effect::Wake { ticket: *ticket });
                self.steers.push(prompt);
                return;
            }
        };
        if self.items.len() >= LIMIT {
            out.push(Effect::Notice(Notice::Full));
        } else {
            let item = self.item(prompt, false);
            self.items.push_back(item);
            out.push(Effect::Notice(Notice::Queued(refusal)));
        }
    }

    /// The turn for `ticket` ended. A stale or repeated ticket matches
    /// nothing and changes nothing.
    fn ended(&mut self, ticket: Ticket, end: End, reason: Option<String>, out: &mut Vec<Effect>) {
        let unacked = match std::mem::take(&mut self.turn) {
            Turn::Sending { ticket: t, item } if t == ticket => Some(item),
            Turn::Running { ticket: t, .. } if t == ticket => None,
            Turn::Stopping { ticket: t, unacked } if t == ticket => unacked,
            turn => {
                self.turn = turn;
                return;
            }
        };
        self.advance = None;
        // After the send-now prompts: steering the turn never read (it
        // answers the turn that just ended, in the order typed), then a
        // prompt that never started, then the rest.
        let mut at = self.items.iter().take_while(|item| item.now).count();
        let returned = self.steers.len();
        for steer in std::mem::take(&mut self.steers) {
            let item = self.item(steer, false);
            self.items.insert(at, item);
            at += 1;
        }
        if returned > 0 {
            out.push(Effect::Notice(Notice::SteersReturned(returned)));
        }
        if let Some(mut item) = unacked
            && end != End::Finished
        {
            item.failed.clone_from(&reason);
            self.items.insert(at, item);
        }
        let now = self.items.front().is_some_and(|item| item.now);
        let hold = match end {
            End::Finished => None,
            End::Failed => Some(Hold::Failed(reason.unwrap_or_default())),
            // A stop made to send now is not a pause.
            End::Stopped => (!now && !self.items.is_empty()).then_some(Hold::Stopped),
        };
        if let Some(hold) = hold {
            out.push(Effect::Notice(Notice::Held(hold.clone())));
            self.held = Some(hold);
        }
        if now {
            let mut item = self.items.pop_front().unwrap();
            item.now = false;
            for rest in &mut self.items {
                rest.now = false;
            }
            self.send(item, out);
        } else {
            self.send_front(out);
        }
    }

    fn send_front(&mut self, out: &mut Vec<Effect>) {
        if self.held.is_none()
            && let Some(item) = self.items.pop_front()
        {
            self.send(item, out);
        }
    }

    fn send(&mut self, item: Item, out: &mut Vec<Effect>) {
        self.next += 1;
        let ticket = Ticket(self.next);
        if item.advance {
            self.advance = Some(ticket);
        }
        out.push(Effect::Send {
            ticket,
            id: item.id,
            prompt: item.prompt.clone(),
        });
        self.turn = Turn::Sending { ticket, item };
    }

    fn item(&mut self, prompt: Outgoing, advance: bool) -> Item {
        self.next += 1;
        Item {
            id: ItemId(self.next),
            prompt,
            advance,
            now: false,
            failed: None,
        }
    }

    fn position(&self, id: ItemId, out: &mut Vec<Effect>) -> Option<usize> {
        let at = self.items.iter().position(|item| item.id == id);
        if at.is_none() {
            out.push(Effect::Notice(Notice::Gone(id)));
        }
        at
    }

    fn live(&self) -> Option<Ticket> {
        match self.turn {
            Turn::Idle => None,
            Turn::Sending { ticket, .. }
            | Turn::Running { ticket, .. }
            | Turn::Stopping { ticket, .. } => Some(ticket),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composer::attach::Attachment;
    use std::collections::{BTreeMap, BTreeSet};

    fn p(text: &str) -> Outgoing {
        Outgoing::text(text)
    }

    fn sent(effects: &[Effect]) -> Vec<(Ticket, String)> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Send { ticket, prompt, .. } => Some((*ticket, prompt.text.clone())),
                _ => None,
            })
            .collect()
    }

    fn texts(q: &Queue) -> Vec<String> {
        q.items().map(|i| i.prompt.text.clone()).collect()
    }

    fn running(q: &mut Queue, steer: bool) -> Ticket {
        let Turn::Sending { ticket, .. } = q.turn().clone() else {
            panic!("not sending: {:?}", q.turn());
        };
        q.input(Input::Running { ticket, steer });
        ticket
    }

    #[test]
    fn idle_sends_and_busy_queues_in_order() {
        let mut q = Queue::new();
        assert_eq!(sent(&q.input(Input::Submit(p("a")))).len(), 1);
        let a = running(&mut q, false);
        assert!(q.input(Input::Submit(p("b"))).is_empty());
        q.input(Input::Submit(p("c")));
        assert_eq!(texts(&q), ["b", "c"]);
        let effects = q.input(Input::Finished { ticket: a });
        assert_eq!(sent(&effects)[0].1, "b");
        let b = running(&mut q, false);
        assert_eq!(sent(&q.input(Input::Finished { ticket: b }))[0].1, "c");
    }

    #[test]
    fn a_repeated_finished_sends_nothing_more() {
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let a = running(&mut q, false);
        q.input(Input::Submit(p("b")));
        q.input(Input::Submit(p("c")));
        assert_eq!(sent(&q.input(Input::Finished { ticket: a })).len(), 1);
        assert!(q.input(Input::Finished { ticket: a }).is_empty());
        assert_eq!(texts(&q), ["c"]);
        // Also while the next turn has not started yet.
        let b = running(&mut q, false);
        q.input(Input::Finished { ticket: b });
        assert!(q.input(Input::Finished { ticket: b }).is_empty());
        assert!(q.input(Input::Finished { ticket: a }).is_empty());
        assert!(matches!(q.turn(), Turn::Sending { .. }));
    }

    #[test]
    fn a_refused_send_goes_back_first_and_a_retry_keeps_the_order() {
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let a = running(&mut q, false);
        q.input(Input::Submit(p("b")));
        q.input(Input::Submit(p("c")));
        let effects = q.input(Input::Finished { ticket: a });
        let (b, _) = sent(&effects)[0].clone();
        let effects = q.input(Input::Failed {
            ticket: b,
            reason: "worker closed".into(),
        });
        assert!(sent(&effects).is_empty(), "no retry loop");
        assert_eq!(texts(&q), ["b", "c"]);
        assert_eq!(
            q.items().next().unwrap().failed.as_deref(),
            Some("worker closed")
        );
        assert_eq!(q.held(), Some(&Hold::Failed("worker closed".into())));
        // A new prompt waits behind the held ones.
        assert!(sent(&q.input(Input::Submit(p("d")))).is_empty());
        let effects = q.input(Input::Resume);
        assert_eq!(sent(&effects)[0].1, "b");
        let b2 = running(&mut q, false);
        assert_ne!(b, b2);
        assert_eq!(sent(&q.input(Input::Finished { ticket: b2 }))[0].1, "c");
        assert_eq!(texts(&q), ["d"]);
    }

    #[test]
    fn send_now_stops_the_turn_then_goes_before_the_queue() {
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let a = running(&mut q, true);
        q.input(Input::Submit(p("b")));
        let effects = q.input(Input::SendNow(p("now")));
        assert_eq!(effects, [Effect::Stop { ticket: a }]);
        // A second send-now while stopping asks for no second stop and
        // goes after the first.
        assert!(q.input(Input::SendNow(p("now2"))).is_empty());
        assert_eq!(texts(&q), ["now", "now2", "b"]);
        let effects = q.input(Input::Stopped { ticket: a });
        assert_eq!(sent(&effects)[0].1, "now");
        // A stop made to send now does not pause the queue.
        assert_eq!(q.held(), None);
        assert_eq!(texts(&q), ["now2", "b"]);
        assert!(q.items().all(|i| !i.now));
        let now = running(&mut q, false);
        assert_eq!(sent(&q.input(Input::Finished { ticket: now }))[0].1, "now2");
    }

    #[test]
    fn send_now_also_moves_a_queued_prompt() {
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let a = running(&mut q, false);
        q.input(Input::Submit(p("b")));
        q.input(Input::Submit(p("c")));
        let c = q.items().nth(1).unwrap().id;
        assert_eq!(
            q.input(Input::SendQueuedNow(c)),
            [Effect::Stop { ticket: a }]
        );
        assert_eq!(sent(&q.input(Input::Finished { ticket: a }))[0].1, "c");
        assert_eq!(texts(&q), ["b"]);
    }

    #[test]
    fn a_plain_stop_holds_the_queue() {
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let a = running(&mut q, false);
        q.input(Input::Submit(p("b")));
        assert_eq!(q.input(Input::Stop), [Effect::Stop { ticket: a }]);
        assert!(q.input(Input::Stop).is_empty());
        let effects = q.input(Input::Stopped { ticket: a });
        assert_eq!(effects, [Effect::Notice(Notice::Held(Hold::Stopped))]);
        assert_eq!(sent(&q.input(Input::Resume))[0].1, "b");
    }

    #[test]
    fn steering_reaches_a_turn_that_can_take_it() {
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let a = running(&mut q, true);
        assert_eq!(
            q.input(Input::Steer(p("also x"))),
            [Effect::Wake { ticket: a }]
        );
        assert_eq!(q.take_steers(Ticket(999)), Vec::<String>::new());
        assert_eq!(q.take_steers(a), ["also x"]);
        assert!(q.take_steers(a).is_empty());
        assert!(sent(&q.input(Input::Finished { ticket: a })).is_empty());
        assert_eq!(texts(&q), Vec::<String>::new());
    }

    #[test]
    fn steering_falls_back_to_the_queue_and_says_why() {
        let mut q = Queue::new();
        let effects = q.input(Input::Steer(p("idle")));
        assert_eq!(effects[0], Effect::Notice(Notice::SteerSent));
        assert_eq!(sent(&effects)[0].1, "idle");
        let cases = [
            (None, p("early"), SteerRefusal::NotStarted),
            (Some(false), p("plain"), SteerRefusal::Unsupported),
        ];
        for (cap, prompt, why) in cases {
            if let Some(steer) = cap {
                running(&mut q, steer);
            }
            let effects = q.input(Input::Steer(prompt));
            assert_eq!(effects, [Effect::Notice(Notice::Queued(why))]);
        }
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        running(&mut q, true);
        let mut with_file = p("see this");
        with_file
            .attachments
            .push(Attachment::Folder { path: "src".into() });
        assert_eq!(
            q.input(Input::Steer(with_file)),
            [Effect::Notice(Notice::Queued(SteerRefusal::Attachments))]
        );
    }

    #[test]
    fn a_stop_racing_a_steer_loses_no_text() {
        // Steered, then stopped before the turn read it.
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let a = running(&mut q, true);
        q.input(Input::Submit(p("later")));
        q.input(Input::Steer(p("s1")));
        q.input(Input::Steer(p("s2")));
        q.input(Input::Stop);
        let effects = q.input(Input::Stopped { ticket: a });
        assert!(effects.contains(&Effect::Notice(Notice::SteersReturned(2))));
        assert_eq!(texts(&q), ["s1", "s2", "later"]);
        assert_eq!(q.held(), Some(&Hold::Stopped));
        // The ended turn can no longer take them.
        assert!(q.take_steers(a).is_empty());
        assert_eq!(sent(&q.input(Input::Resume))[0].1, "s1");

        // Stop pressed first, then a steer: it is queued, not sent into a
        // turn that is ending.
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let a = running(&mut q, true);
        q.input(Input::Stop);
        assert_eq!(
            q.input(Input::Steer(p("s"))),
            [Effect::Notice(Notice::Queued(SteerRefusal::Stopping))]
        );
        // The turn read steering just before it stopped: none comes back.
        q.input(Input::Steer(p("x")));
        assert!(q.take_steers(a).is_empty());
        q.input(Input::Stopped { ticket: a });
        assert_eq!(texts(&q), ["s", "x"]);

        // Steered, read at the step boundary, then a finish: sent once.
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let a = running(&mut q, true);
        q.input(Input::Steer(p("s")));
        assert_eq!(q.take_steers(a), ["s"]);
        assert!(sent(&q.input(Input::Finished { ticket: a })).is_empty());
        assert!(texts(&q).is_empty());

        // Steered, then a send-now: the send-now goes first.
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let a = running(&mut q, true);
        q.input(Input::Steer(p("s")));
        q.input(Input::SendNow(p("now")));
        let effects = q.input(Input::Stopped { ticket: a });
        assert_eq!(sent(&effects)[0].1, "now");
        assert_eq!(texts(&q), ["s"]);
    }

    #[test]
    fn a_stop_before_the_turn_started_keeps_the_prompt() {
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let Turn::Sending { ticket: a, .. } = q.turn().clone() else {
            panic!()
        };
        q.input(Input::Submit(p("b")));
        assert_eq!(q.input(Input::Stop), [Effect::Stop { ticket: a }]);
        q.input(Input::Stopped { ticket: a });
        assert_eq!(texts(&q), ["a", "b"]);
        // But one that started after all is delivered and does not return.
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        let Turn::Sending { ticket: a, .. } = q.turn().clone() else {
            panic!()
        };
        q.input(Input::Stop);
        q.input(Input::Running {
            ticket: a,
            steer: true,
        });
        q.input(Input::Stopped { ticket: a });
        assert!(texts(&q).is_empty());
        assert_eq!(q.turn(), &Turn::Idle);
    }

    #[test]
    fn ctrl_enter_advances_once_and_only_after_the_turn_starts() {
        let mut q = Queue::new();
        let effects = q.input(Input::SubmitAndAdvance(p("a")));
        assert!(!effects.contains(&Effect::Advance));
        let Turn::Sending { ticket: a, .. } = q.turn().clone() else {
            panic!()
        };
        let effects = q.input(Input::Running {
            ticket: a,
            steer: false,
        });
        assert_eq!(effects, [Effect::Advance]);
        assert!(
            q.input(Input::Running {
                ticket: a,
                steer: false
            })
            .is_empty()
        );

        // While a turn runs it still sends now: stop, send, then advance.
        q.input(Input::Submit(p("queued")));
        assert_eq!(
            q.input(Input::SubmitAndAdvance(p("b"))),
            [Effect::Stop { ticket: a }]
        );
        let effects = q.input(Input::Stopped { ticket: a });
        assert_eq!(sent(&effects)[0].1, "b");
        assert!(!effects.contains(&Effect::Advance));
        let b = running(&mut q, false);
        let _ = b;

        // A refused send stays on this thread, with the prompt kept.
        let mut q = Queue::new();
        q.input(Input::SubmitAndAdvance(p("c")));
        let Turn::Sending { ticket: c, .. } = q.turn().clone() else {
            panic!()
        };
        let effects = q.input(Input::Failed {
            ticket: c,
            reason: "no worker".into(),
        });
        assert!(!effects.contains(&Effect::Advance));
        assert!(
            q.input(Input::Running {
                ticket: c,
                steer: false
            })
            .is_empty()
        );
        assert_eq!(texts(&q), ["c"]);
        // Retried and acknowledged, it advances then.
        q.input(Input::Resume);
        let Turn::Sending { ticket, .. } = q.turn().clone() else {
            panic!()
        };
        assert_eq!(
            q.input(Input::Running {
                ticket,
                steer: false
            }),
            [Effect::Advance]
        );
    }

    #[test]
    fn queued_prompts_edit_remove_and_reorder() {
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        running(&mut q, false);
        for t in ["b", "c", "d"] {
            q.input(Input::Submit(p(t)));
        }
        let ids: Vec<ItemId> = q.items().map(|i| i.id).collect();
        q.input(Input::Edit(ids[0], p("B")));
        q.input(Input::Move(ids[2], 0));
        assert_eq!(texts(&q), ["d", "B", "c"]);
        q.input(Input::Move(ids[0], 99));
        assert_eq!(texts(&q), ["d", "c", "B"]);
        q.input(Input::Remove(ids[1]));
        assert_eq!(texts(&q), ["d", "B"]);
        assert_eq!(
            q.input(Input::Remove(ids[1])),
            [Effect::Notice(Notice::Gone(ids[1]))]
        );
    }

    #[test]
    fn a_full_queue_refuses_and_keeps_the_draft() {
        let mut q = Queue::new();
        q.input(Input::Submit(p("a")));
        running(&mut q, false);
        for n in 0..LIMIT {
            q.input(Input::Submit(p(&n.to_string())));
        }
        assert_eq!(
            q.input(Input::Submit(p("x"))),
            [Effect::Notice(Notice::Full)]
        );
        assert_eq!(
            q.input(Input::SendNow(p("x"))),
            [Effect::Notice(Notice::Full)]
        );
        assert_eq!(q.items().count(), LIMIT);
    }

    /// xorshift64*: a fixed seed replays the same run.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// Where each prompt is, by its text. Every prompt typed is in exactly
    /// one place, and none starts a turn twice.
    fn places(q: &Queue) -> Vec<String> {
        let mut all: Vec<String> = texts(q);
        all.extend(q.steers.iter().map(|s| s.text.clone()));
        match &q.turn {
            Turn::Sending { item, .. }
            | Turn::Stopping {
                unacked: Some(item),
                ..
            } => all.push(item.prompt.text.clone()),
            _ => {}
        }
        all
    }

    #[test]
    fn random_runs_keep_order_and_never_lose_or_repeat_a_prompt() {
        for seed in 1..=200u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let mut q = Queue::new();
            let mut typed = 0usize;
            // Prompts out of the model's hands: started, read as steering,
            // removed, or refused for a full queue.
            let mut gone: BTreeSet<String> = BTreeSet::new();
            let mut started: BTreeMap<String, usize> = BTreeMap::new();
            let mut tickets: BTreeMap<Ticket, String> = BTreeMap::new();
            let mut old: Vec<Ticket> = Vec::new();
            for step in 0..400 {
                let live = q.live();
                let before: Vec<ItemId> = q.items().map(|i| i.id).collect();
                let before_now: BTreeSet<ItemId> =
                    q.items().filter(|i| i.now).map(|i| i.id).collect();
                let mut text = || {
                    typed += 1;
                    format!("p{typed}")
                };
                let input = match rng.below(16) {
                    0..=2 => Input::Submit(p(&text())),
                    3 => Input::SendNow(p(&text())),
                    4 => Input::SubmitAndAdvance(p(&text())),
                    5 => Input::Steer(p(&text())),
                    6 => Input::Stop,
                    7 => Input::Resume,
                    8 if !before.is_empty() => {
                        let id = before[rng.below(before.len())];
                        if rng.below(2) == 0 {
                            Input::Remove(id)
                        } else {
                            Input::Move(id, rng.below(before.len() + 1))
                        }
                    }
                    9 if !before.is_empty() => {
                        Input::SendQueuedNow(before[rng.below(before.len())])
                    }
                    10 if !old.is_empty() => {
                        // A late or repeated event for an ended turn.
                        let ticket = old[rng.below(old.len())];
                        match rng.below(4) {
                            0 => Input::Finished { ticket },
                            1 => Input::Stopped { ticket },
                            2 => Input::Running {
                                ticket,
                                steer: true,
                            },
                            _ => Input::Failed {
                                ticket,
                                reason: "late".into(),
                            },
                        }
                    }
                    _ => match live {
                        Some(ticket) => match rng.below(5) {
                            0 | 1 => Input::Running {
                                ticket,
                                steer: rng.below(2) == 0,
                            },
                            2 => Input::Finished { ticket },
                            3 => Input::Stopped { ticket },
                            _ => Input::Failed {
                                ticket,
                                reason: "refused".into(),
                            },
                        },
                        None => Input::Resume,
                    },
                };
                // The host only reports Finished for a turn that started.
                if let Input::Finished { ticket } = input
                    && Some(ticket) == live
                    && !matches!(
                        q.turn,
                        Turn::Running { .. } | Turn::Stopping { unacked: None, .. }
                    )
                {
                    continue;
                }
                let typed_text = match &input {
                    Input::Submit(o)
                    | Input::SendNow(o)
                    | Input::SubmitAndAdvance(o)
                    | Input::Steer(o) => Some(o.text.clone()),
                    _ => None,
                };
                let starts = match (&input, &q.turn) {
                    (Input::Running { ticket, .. }, Turn::Sending { ticket: t, item })
                    | (
                        Input::Running { ticket, .. },
                        Turn::Stopping {
                            ticket: t,
                            unacked: Some(item),
                        },
                    ) if t == ticket => Some(item.prompt.text.clone()),
                    _ => None,
                };
                let removed = match &input {
                    Input::Remove(id) => q
                        .items()
                        .find(|i| i.id == *id)
                        .map(|i| i.prompt.text.clone()),
                    _ => None,
                };
                let moved = matches!(input, Input::Move(..) | Input::SendQueuedNow(_));
                let input_dbg = format!("{input:?}");
                let effects = q.input(input);
                let ctx = || format!("seed {seed} step {step} {input_dbg}");

                if let Some(t) = starts {
                    *started.entry(t.clone()).or_default() += 1;
                    assert_eq!(started[&t], 1, "{t} started twice, {}", ctx());
                    gone.insert(t);
                }
                if let Some(t) = removed {
                    gone.insert(t);
                }
                if effects.contains(&Effect::Notice(Notice::Full)) {
                    gone.insert(typed_text.clone().unwrap());
                }
                let sends = sent(&effects);
                assert!(sends.len() <= 1, "{}", ctx());
                for (ticket, text) in &sends {
                    assert!(tickets.insert(*ticket, text.clone()).is_none());
                    assert!(!started.contains_key(text), "resent {text}, {}", ctx());
                }
                if let Some(ticket) = live
                    && q.live() != Some(ticket)
                {
                    old.push(ticket);
                }
                // The host's turn reads steering now and then.
                if let Some(ticket) = q.live()
                    && rng.below(4) == 0
                {
                    for t in q.take_steers(ticket) {
                        gone.insert(t);
                    }
                }

                // Nothing lost, nothing in two places.
                let here = places(&q);
                let unique: BTreeSet<&String> = here.iter().collect();
                assert_eq!(unique.len(), here.len(), "duplicate, {}", ctx());
                for t in &here {
                    assert!(!gone.contains(t), "{t} both gone and held, {}", ctx());
                }
                assert_eq!(here.len() + gone.len(), typed, "lost a prompt, {}", ctx());

                // FIFO: prompts that stay keep their order unless moved.
                if !moved {
                    let after: Vec<ItemId> = q.items().map(|i| i.id).collect();
                    let kept: Vec<ItemId> = before
                        .iter()
                        .copied()
                        .filter(|id| after.contains(id))
                        .collect();
                    let order: Vec<ItemId> = after
                        .iter()
                        .copied()
                        .filter(|id| before.contains(id))
                        .collect();
                    assert_eq!(kept, order, "reordered, {}", ctx());
                    // A prompt sent from the queue skips no one, unless
                    // it was sent now.
                    if let Some(Effect::Send { id, .. }) =
                        effects.iter().find(|e| matches!(e, Effect::Send { .. }))
                        && let Some(at) = before.iter().position(|b| b == id)
                        && !before_now.contains(id)
                    {
                        for skipped in &before[..at] {
                            assert!(after.contains(skipped), "skipped, {}", ctx());
                        }
                    }
                }
                // Idle with prompts waiting means held.
                if q.turn == Turn::Idle && q.items().next().is_some() {
                    assert!(q.held().is_some(), "stalled, {}", ctx());
                }
                assert!(q.items().count() <= LIMIT + typed);
            }
        }
    }
}
