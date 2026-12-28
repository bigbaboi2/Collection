//! Play queue: order, shuffle and repeat. Pure logic, no I/O.
use crate::model::Track;
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Queue {
    pub tracks: Vec<Track>,
    /// Play order: indices into `tracks`.
    order: Vec<usize>,
    /// Position inside `order`.
    pos: usize,
    /// Number of manually queued "up next" tracks immediately after `pos`.
    #[serde(skip)]
    manual_pending: usize,
    pub shuffle: bool,
    pub repeat: Repeat,
}

impl Queue {
    pub fn current(&self) -> Option<&Track> {
        self.tracks.get(*self.order.get(self.pos)?)
    }

    pub fn peek_next(&self) -> Option<&Track> {
        if self.order.is_empty() {
            return None;
        }
        if self.pos + 1 < self.order.len() {
            self.tracks.get(self.order[self.pos + 1])
        } else if self.repeat == Repeat::All {
            self.tracks.get(self.order[0])
        } else {
            None
        }
    }

    pub fn current_index(&self) -> Option<usize> {
        self.order.get(self.pos).copied()
    }

    pub fn remaining_after_current(&self) -> usize {
        if self.order.is_empty() || self.pos + 1 >= self.order.len() {
            0
        } else {
            self.order.len() - self.pos - 1
        }
    }

    pub fn last_track(&self) -> Option<&Track> {
        self.tracks.get(*self.order.last()?)
    }

    /// Replace the queue and start at `start`.
    pub fn set(&mut self, tracks: Vec<Track>, start: usize) {
        self.tracks = tracks;
        self.reorder(start.min(self.tracks.len().saturating_sub(1)));
    }

    fn reorder(&mut self, current: usize) {
        self.order = (0..self.tracks.len()).collect();
        if self.tracks.is_empty() {
            self.pos = 0;
        } else if self.shuffle {
            self.order.retain(|&i| i != current);
            self.order.shuffle(&mut rand::rng());
            self.order.insert(0, current);
            self.pos = 0;
        } else {
            self.pos = current;
        }
        self.manual_pending = 0;
    }

    pub fn set_shuffle(&mut self, on: bool) {
        self.shuffle = on;
        let cur = self.current_index().unwrap_or(0);
        self.reorder(cur);
    }

    pub fn push(&mut self, t: Track) {
        self.tracks.push(t);
        self.order.push(self.tracks.len() - 1);
    }

    pub fn play_next(&mut self, t: Track) {
        self.tracks.push(t);
        let at = (self.pos + 1).min(self.order.len());
        self.order.insert(at, self.tracks.len() - 1);
        self.manual_pending = (self.manual_pending + 1).min(self.remaining_after_current());
    }

    /// Add a track manually as "up next", preserving insertion order when
    /// multiple tracks are queued back-to-back.
    pub fn enqueue_manual(&mut self, t: Track) {
        if self.order.is_empty() {
            self.push(t);
            self.pos = 0;
            self.manual_pending = 0;
            return;
        }
        self.tracks.push(t);
        let offset = 1 + self.manual_pending.min(self.remaining_after_current());
        let at = (self.pos + offset).min(self.order.len());
        self.order.insert(at, self.tracks.len() - 1);
        self.manual_pending += 1;
    }

    pub fn jump(&mut self, index: usize) {
        if let Some(p) = self.order.iter().position(|&i| i == index) {
            self.pos = p;
            self.manual_pending = 0;
        }
    }

    pub fn remove(&mut self, index: usize) {
        if index >= self.tracks.len() {
            return;
        }
        let at = self.order.iter().position(|&i| i == index).unwrap_or(0);
        self.order.remove(at);
        self.tracks.remove(index);
        for i in &mut self.order {
            if *i > index {
                *i -= 1;
            }
        }
        if at < self.pos {
            self.pos -= 1;
        } else if at > self.pos && at <= self.pos + self.manual_pending {
            self.manual_pending = self.manual_pending.saturating_sub(1);
        }
        self.pos = self.pos.min(self.order.len().saturating_sub(1));
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
        self.order.clear();
        self.pos = 0;
        self.manual_pending = 0;
    }

    /// Move forward. `auto` means the track ended by itself (repeat-one applies).
    /// Returns false when playback should stop.
    pub fn advance(&mut self, auto: bool) -> bool {
        if self.order.is_empty() {
            return false;
        }
        if auto && self.repeat == Repeat::One {
            return true;
        }
        if self.pos + 1 < self.order.len() {
            self.pos += 1;
            self.manual_pending = self.manual_pending.saturating_sub(1);
            true
        } else if self.repeat == Repeat::All {
            self.pos = 0;
            self.manual_pending = 0;
            true
        } else {
            false
        }
    }

    pub fn back(&mut self) {
        if self.pos > 0 {
            self.pos -= 1;
        } else if self.repeat == Repeat::All {
            self.pos = self.order.len().saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Source;

    fn tracks(n: usize) -> Vec<Track> {
        (0..n)
            .map(|i| Track {
                source: Source::YouTube,
                id: i.to_string(),
                title: i.to_string(),
                artist: String::new(),
                duration_ms: 0,
                art_url: None,
                url: String::new(),
                license: None,
                attribution: None,
                genres: vec![],
                drm_restricted: false,
            })
            .collect()
    }
    fn id(q: &Queue) -> &str {
        &q.current().unwrap().id
    }

    #[test]
    fn end_of_queue_and_repeat_modes() {
        let mut q = Queue::default();
        q.set(tracks(3), 2);
        assert!(!q.advance(true));
        q.repeat = Repeat::All;
        assert!(q.advance(true));
        assert_eq!(id(&q), "0");
        q.back();
        assert_eq!(id(&q), "2");
        q.repeat = Repeat::One;
        assert!(q.advance(true));
        assert_eq!(id(&q), "2");
        assert!(!q.advance(false), "manual next leaves repeat-one");
    }

    #[test]
    fn shuffle_keeps_current_and_plays_each_once() {
        let mut q = Queue::default();
        q.set(tracks(20), 7);
        q.set_shuffle(true);
        assert_eq!(id(&q), "7");
        let mut seen = vec![id(&q).to_string()];
        while q.advance(true) {
            seen.push(id(&q).to_string());
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 20);
    }

    #[test]
    fn remove_and_play_next() {
        let mut q = Queue::default();
        q.set(tracks(4), 2);
        q.remove(0);
        assert_eq!(id(&q), "2");
        q.play_next(tracks(10).pop().unwrap());
        assert!(q.advance(false));
        assert_eq!(id(&q), "9");
        q.remove(q.current_index().unwrap());
        assert_eq!(id(&q), "3");
        q.clear();
        assert!(q.current().is_none());
        assert!(!q.advance(true));
    }

    #[test]
    fn enqueue_manual_preserves_order_after_current() {
        let mut q = Queue::default();
        q.set(tracks(3), 0);
        let a = Track {
            source: Source::YouTube,
            id: "a".into(),
            title: "A".into(),
            artist: String::new(),
            duration_ms: 0,
            art_url: None,
            url: String::new(),
            license: None,
            attribution: None,
            genres: vec![],
            drm_restricted: false,
        };
        let b = Track {
            id: "b".into(),
            title: "B".into(),
            ..a.clone()
        };
        q.enqueue_manual(a);
        q.enqueue_manual(b);
        assert_eq!(q.peek_next().unwrap().id, "a");
        assert!(q.advance(false));
        assert_eq!(id(&q), "a");
        assert!(q.advance(false));
        assert_eq!(id(&q), "b");
        assert!(q.advance(false));
        assert_eq!(id(&q), "1");
    }
}
