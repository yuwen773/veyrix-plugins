use chrono::{
    DateTime, FixedOffset, Local, LocalResult, NaiveDate, NaiveDateTime, TimeDelta, TimeZone,
};
use std::sync::Mutex;

pub trait WallTimeZone: Clone + Send + Sync + 'static {
    fn resolve_local(&self, local: NaiveDateTime) -> LocalResult<DateTime<FixedOffset>>;
    fn local_date(&self, instant: DateTime<FixedOffset>) -> NaiveDate;
}

impl WallTimeZone for FixedOffset {
    fn resolve_local(&self, local: NaiveDateTime) -> LocalResult<DateTime<FixedOffset>> {
        self.from_local_datetime(&local)
            .map(|value| value.fixed_offset())
    }

    fn local_date(&self, instant: DateTime<FixedOffset>) -> NaiveDate {
        instant.with_timezone(self).date_naive()
    }
}

impl WallTimeZone for Local {
    fn resolve_local(&self, local: NaiveDateTime) -> LocalResult<DateTime<FixedOffset>> {
        Local
            .from_local_datetime(&local)
            .map(|value| value.fixed_offset())
    }

    fn local_date(&self, instant: DateTime<FixedOffset>) -> NaiveDate {
        instant.with_timezone(&Local).date_naive()
    }
}

pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> DateTime<FixedOffset>;
}

pub fn next_local_midnight(now: DateTime<FixedOffset>) -> DateTime<FixedOffset> {
    let local_now = now.with_timezone(&Local);
    let Some(tomorrow) = local_now.date_naive().succ_opt() else {
        return now;
    };
    let Some(midnight) = tomorrow.and_hms_opt(0, 0, 0) else {
        return now;
    };
    match Local.from_local_datetime(&midnight) {
        LocalResult::Single(value) => value.fixed_offset(),
        LocalResult::Ambiguous(earliest, _) => earliest.fixed_offset(),
        LocalResult::None => (1..=3)
            .find_map(|hour| {
                tomorrow
                    .and_hms_opt(hour, 0, 0)
                    .and_then(|value| Local.from_local_datetime(&value).earliest())
            })
            .map(|value| value.fixed_offset())
            .unwrap_or(now),
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<FixedOffset> {
        Local::now().fixed_offset()
    }
}

#[derive(Clone, Debug)]
pub struct ManualClock {
    now: std::sync::Arc<Mutex<DateTime<FixedOffset>>>,
}

impl ManualClock {
    pub fn new(now: DateTime<FixedOffset>) -> Self {
        Self {
            now: std::sync::Arc::new(Mutex::new(now)),
        }
    }

    pub fn set(&self, now: DateTime<FixedOffset>) {
        *self.now.lock().expect("manual clock lock") = now;
    }

    pub fn advance(&self, delta: TimeDelta) {
        let mut now = self.now.lock().expect("manual clock lock");
        *now += delta;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<FixedOffset> {
        *self.now.lock().expect("manual clock lock")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_clock_moves_without_touching_the_system_clock() {
        let start = DateTime::parse_from_rfc3339("2026-12-13T18:00:00+08:00").unwrap();
        let clock = ManualClock::new(start);
        assert_eq!(clock.now(), start);
        clock.advance(TimeDelta::minutes(5));
        assert_eq!(clock.now(), start + TimeDelta::minutes(5));
    }

    #[test]
    fn next_local_midnight_is_after_now_and_at_midnight() {
        let now = Local::now().fixed_offset();
        let next = next_local_midnight(now);
        assert!(next > now);
        assert_eq!(
            next.with_timezone(&Local).time(),
            chrono::NaiveTime::from_hms_opt(0, 0, 0).unwrap()
        );
    }
}
