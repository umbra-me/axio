//! Follow-ups: prompts sent with Alt+Enter while a turn runs. Each starts as
//! a turn of its own once the turn before it ends, unlike a line sent with
//! Enter, which joins the running turn at its next step.

use axio_core::text::{clean, clip};
use std::collections::VecDeque;

#[derive(Default)]
pub struct Queue {
    items: VecDeque<String>,
    /// Esc stopped a turn: the queue waits for the user instead of starting.
    held: bool,
}

impl Queue {
    /// Adds a follow-up and returns its place in the queue, from 1.
    pub fn push(&mut self, text: String) -> usize {
        self.items.push_back(text);
        self.items.len()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The follow-up to start now, unless Esc is holding the queue.
    pub fn next(&mut self) -> Option<String> {
        if self.held {
            return None;
        }
        self.items.pop_front()
    }

    /// Esc stopped the turn: keep the queue, but start nothing until the
    /// user sends a prompt.
    pub fn hold(&mut self) {
        self.held = !self.items.is_empty();
    }

    /// The user sent a prompt: the queue runs again after it.
    pub fn release(&mut self) {
        self.held = false;
    }

    #[cfg(test)]
    fn held(&self) -> bool {
        self.held
    }

    /// Takes the last follow-up back to edit.
    pub fn pull_last(&mut self) -> Option<String> {
        let last = self.items.pop_back();
        if self.items.is_empty() {
            self.held = false;
        }
        last
    }

    /// Empties the queue and returns how many it dropped.
    pub fn clear(&mut self) -> usize {
        self.held = false;
        std::mem::take(&mut self.items).len()
    }

    /// The rows shown under the prompt: a count with the keys, then the
    /// first line of each follow-up, without the escapes it may carry.
    pub fn lines(&self) -> Vec<String> {
        if self.items.is_empty() {
            return Vec::new();
        }
        let run = if self.held {
            "Enter runs them"
        } else {
            "they run after the next turn"
        };
        let mut rows = vec![format!(
            "{} queued · {run} · Up edits the last · /queue clear empties it",
            self.items.len()
        )];
        for (i, item) in self.items.iter().enumerate() {
            rows.push(format!("  {}. {}", i + 1, clip(&clean(item), 72)));
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(items: &[&str]) -> Queue {
        let mut q = Queue::default();
        for i in items {
            q.push(i.to_string());
        }
        q
    }

    #[test]
    fn follow_ups_start_in_the_order_they_were_queued() {
        let mut q = Queue::default();
        assert_eq!(q.push("one".into()), 1);
        assert_eq!(q.push("two".into()), 2);
        assert_eq!(q.next().as_deref(), Some("one"));
        assert_eq!(q.next().as_deref(), Some("two"));
        assert_eq!(q.next(), None);
    }

    #[test]
    fn a_stopped_turn_holds_the_queue_until_a_prompt_is_sent() {
        let mut q = queue(&["one", "two"]);
        q.hold();
        assert!(q.held());
        assert_eq!(q.next(), None, "Esc keeps the queue without running it");
        assert_eq!(q.len(), 2);
        q.release();
        assert_eq!(q.next().as_deref(), Some("one"));
    }

    #[test]
    fn holding_an_empty_queue_holds_nothing_later() {
        let mut q = Queue::default();
        q.hold();
        q.push("later".into());
        assert_eq!(q.next().as_deref(), Some("later"));
    }

    #[test]
    fn up_takes_back_the_last_follow_up() {
        let mut q = queue(&["one", "two"]);
        q.hold();
        assert_eq!(q.pull_last().as_deref(), Some("two"));
        assert!(q.held(), "the rest still waits");
        assert_eq!(q.pull_last().as_deref(), Some("one"));
        assert_eq!(q.pull_last(), None);
        assert!(!q.held());
    }

    #[test]
    fn rows_never_carry_escapes_or_carriage_returns() {
        let q = queue(&["a\x1b[31mred\x1b[0m\rb\x1b]0;t\x07"]);
        assert_eq!(q.lines()[1], "  1. aredb");
    }

    #[test]
    fn clear_says_how_many_it_dropped() {
        let mut q = queue(&["one", "two"]);
        q.hold();
        assert_eq!(q.clear(), 2);
        assert!(!q.held());
        assert_eq!(q.clear(), 0);
    }

    #[test]
    fn lines_show_the_count_and_the_first_line_of_each() {
        assert!(Queue::default().lines().is_empty());
        let mut q = queue(&["fix the tests\nthen more", "two"]);
        q.hold();
        assert_eq!(
            q.lines(),
            [
                "2 queued · Enter runs them · Up edits the last · /queue clear empties it",
                "  1. fix the tests…",
                "  2. two",
            ]
        );
    }
}
