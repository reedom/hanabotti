//! Decides what deserves a macOS notification, and when.
use crate::store::{Item, Level, Source};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    One(Box<Item>),
    /// Several items that became due while nobody could be notified.
    Digest {
        keys: Vec<String>,
    },
}

const REPEAT_INTERVAL_MS: i64 = 5 * 60_000;
/// Being this late means that the Mac was asleep or the app was closed.
const OVERDUE_MS: i64 = 60_000;

/// Time in which the user may answer without a notification.
const QUESTION_WAIT_MS: i64 = 10_000;
const OUTAGE_LIMIT_MS: i64 = 5 * 60_000;

/// Time in which an item can still resolve itself.
fn wait_ms(source: Source) -> i64 {
    match source {
        Source::Claude => 10_000,
        Source::Linear => 60_000,
        Source::Github | Source::Slack => 0,
    }
}

pub fn due(items: &[Item], now: i64) -> Vec<Notice> {
    let due = items.iter().filter_map(|item| Some((item, due_at(item)?))).filter(|(_, due_at)| *due_at <= now);
    let (overdue, on_time): (Vec<_>, Vec<_>) = due.partition(|(_, due_at)| now - due_at >= OVERDUE_MS);
    let one = |(item, _): &(&Item, i64)| Notice::One(Box::new((*item).clone()));
    let mut notices: Vec<Notice> = on_time.iter().map(one).collect();
    if overdue.len() >= 2 {
        notices.push(Notice::Digest { keys: overdue.iter().map(|(item, _)| item.key.clone()).collect() });
    } else {
        notices.extend(overdue.iter().map(one));
    }
    notices
}

fn due_at(item: &Item) -> Option<i64> {
    let attention_at = item.attention_at.filter(|_| !item.done && item.level == Level::Attention)?;
    let after_wait = attention_at + wait_ms(item.source);
    match item.notified_at {
        Some(notified_at) if notified_at >= attention_at => None,
        Some(notified_at) => Some(after_wait.max(notified_at + REPEAT_INTERVAL_MS)),
        None => Some(after_wait),
    }
}

/// Splits what is due into the ones to show and the ones to sum up. `waited` says how long each one waits already.
pub fn due_questions<T>(questions: Vec<T>, waited: impl Fn(&T) -> i64) -> (Vec<T>, Vec<T>) {
    let due = questions.into_iter().filter(|question| waited(question) >= QUESTION_WAIT_MS);
    let (mut late, mut on_time): (Vec<T>, Vec<T>) =
        due.partition(|question| waited(question) - QUESTION_WAIT_MS >= OVERDUE_MS);
    if late.len() < 2 {
        on_time.append(&mut late);
    }
    (on_time, late)
}

/// Watches one connection.
#[derive(Debug, Default)]
pub struct Outage {
    since: Option<i64>,
    checked_at: i64,
    is_notified: bool,
}

impl Outage {
    /// True when the connection has failed for so long that the user should know.
    pub fn is_due(&mut self, is_failing: bool, now: i64) -> bool {
        let has_slept = now - self.checked_at >= OVERDUE_MS;
        self.checked_at = now;
        if !is_failing {
            *self = Outage { checked_at: now, ..Outage::default() };
            return false;
        }
        // The time asleep says nothing about the connection.
        let since = if has_slept { now } else { self.since.unwrap_or(now) };
        self.since = Some(since);
        !self.is_notified && now - since >= OUTAGE_LIMIT_MS
    }

    pub fn mark_notified(&mut self) {
        self.is_notified = true;
    }
}

#[derive(Debug, Default)]
pub struct Outages {
    pub slack: Outage,
    pub github: Outage,
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: i64 = 1_800_000_000_000;

    fn item(key: &str, source: Source) -> Item {
        Item {
            key: key.into(),
            source,
            level: Level::Attention,
            title: String::new(),
            summary: String::new(),
            actor: String::new(),
            target: String::new(),
            open_events: 1,
            occurred_at: START,
            attention_at: Some(START),
            notified_at: None,
            done: false,
            unclassified: false,
            withheld: None,
            withheld_title: None,
        }
    }

    fn count(item: &Item, elapsed: i64) -> usize {
        due(std::slice::from_ref(item), START + elapsed).len()
    }

    #[test]
    fn each_source_waits_its_own_time() {
        for (source, wait) in [(Source::Claude, 10_000), (Source::Linear, 60_000)] {
            assert_eq!((count(&item("a", source), wait - 1), count(&item("a", source), wait)), (0, 1), "{source:?}");
        }
        assert_eq!((count(&item("a", Source::Github), 0), count(&item("a", Source::Slack), 0)), (1, 1));
    }

    #[test]
    fn info_and_done_never_notify() {
        let info = Item { level: Level::Info, attention_at: None, ..item("a", Source::Slack) };
        let done = Item { done: true, ..item("a", Source::Slack) };
        assert_eq!((count(&info, 1_000), count(&done, 1_000)), (0, 0));
    }

    #[test]
    fn notified_item_stays_quiet_until_something_new_arrives() {
        let seen = Item { notified_at: Some(START + 1), ..item("a", Source::Slack) };
        assert_eq!(count(&seen, 600_000), 0);
    }

    #[test]
    fn same_item_notifies_at_most_every_five_minutes() {
        let again = Item { notified_at: Some(START - 1_000), ..item("a", Source::Slack) };
        assert_eq!((count(&again, 298_999), count(&again, 299_000)), (0, 1));
    }

    #[test]
    fn overdue_items_become_one_digest() {
        let items = [item("a", Source::Slack), item("b", Source::Github), item("c", Source::Claude)];
        assert_eq!(due(&items, START + 70_000), [Notice::Digest { keys: vec!["a".into(), "b".into(), "c".into()] }]);
    }

    #[test]
    fn one_overdue_item_is_shown_by_itself() {
        let fresh = Item { attention_at: Some(START + 3_600_000), ..item("b", Source::Slack) };
        let notices = due(&[item("a", Source::Slack), fresh], START + 3_600_000);
        assert!(matches!(&notices[..], [Notice::One(_), Notice::One(_)]), "{notices:?}");
    }

    fn due_waits(waits: &[i64]) -> (Vec<i64>, Vec<i64>) {
        due_questions(waits.to_vec(), |wait| *wait)
    }

    #[test]
    fn late_questions_become_one_notice() {
        assert_eq!(due_waits(&[9_999, 10_000, 69_999]), (vec![10_000, 69_999], vec![]));
        assert_eq!(due_waits(&[70_000, 10_000]), (vec![10_000, 70_000], vec![]));
        assert_eq!(due_waits(&[90_000, 70_000, 10_000]), (vec![10_000], vec![90_000, 70_000]));
    }

    #[test]
    fn short_outage_stays_quiet() {
        let mut outage = Outage::default();
        let mut due_after = |seconds: std::ops::Range<i64>, is_failing: bool| {
            seconds.filter(|second| outage.is_due(is_failing, START + second * 1_000)).count()
        };
        assert_eq!(due_after(0..299, true), 0);
        assert_eq!(due_after(299..300, false), 0);
        assert_eq!(due_after(300..600, true), 0);
        assert_eq!(due_after(600..601, true), 1);
        // The Mac slept in between.
        assert_eq!(due_after(4_000..4_300, true), 0);
        assert_eq!(due_after(4_300..4_301, true), 1);
    }

    #[test]
    fn outage_notifies_once_until_it_recovers() {
        let mut outage = Outage::default();
        let mut count = 0;
        for second in 0..2_000 {
            if outage.is_due(second != 1_000, START + second * 1_000) {
                outage.mark_notified();
                count += 1;
            }
        }
        assert_eq!(count, 2);
    }
}
