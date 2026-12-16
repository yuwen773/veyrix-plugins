use crate::model::{AppId, CATCH_UP_WINDOW, LocalTime, Schedule};
use crate::time::WallTimeZone;
use chrono::{DateTime, FixedOffset, LocalResult, NaiveDate, NaiveDateTime, TimeDelta};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Occurrence {
    pub app_id: AppId,
    pub occurrence_date: NaiveDate,
    pub scheduled_at: DateTime<FixedOffset>,
    pub time_local: LocalTime,
}

impl Occurrence {
    pub fn is_within_catch_up(&self, now: DateTime<FixedOffset>) -> bool {
        now >= self.scheduled_at && now - self.scheduled_at <= CATCH_UP_WINDOW
    }

    pub fn is_past_catch_up(&self, now: DateTime<FixedOffset>) -> bool {
        now - self.scheduled_at > CATCH_UP_WINDOW
    }
}

#[derive(Clone, Debug)]
pub struct OccurrenceCalculator<Z> {
    zone: Z,
}

impl<Z: WallTimeZone> OccurrenceCalculator<Z> {
    pub fn new(zone: Z) -> Self {
        Self { zone }
    }

    pub fn zone(&self) -> &Z {
        &self.zone
    }

    pub fn for_date(&self, schedule: &Schedule, date: NaiveDate) -> Option<Occurrence> {
        let local = date.and_time(schedule.time_local.to_naive());
        let instant = resolve_local(&self.zone, local)?;
        Some(Occurrence {
            app_id: schedule.app_id,
            occurrence_date: date,
            scheduled_at: instant,
            time_local: schedule.time_local,
        })
    }

    pub fn candidates(&self, schedule: &Schedule, now: DateTime<FixedOffset>) -> Vec<Occurrence> {
        let today = self.zone.local_date(now);
        let yesterday = today - TimeDelta::days(1);
        let mut values = Vec::with_capacity(2);
        if let Some(value) = self.for_date(schedule, yesterday) {
            values.push(value);
        }
        if let Some(value) = self.for_date(schedule, today) {
            values.push(value);
        }
        values.sort_by_key(|value| value.scheduled_at);
        values
    }

    pub fn latest_due(
        &self,
        schedule: &Schedule,
        now: DateTime<FixedOffset>,
    ) -> Option<Occurrence> {
        self.candidates(schedule, now)
            .into_iter()
            .filter(|value| value.scheduled_at <= now)
            .max_by_key(|value| value.scheduled_at)
    }

    pub fn pending(&self, schedule: &Schedule, now: DateTime<FixedOffset>) -> Option<Occurrence> {
        self.candidates(schedule, now)
            .into_iter()
            .filter(|value| value.scheduled_at <= now && value.is_within_catch_up(now))
            .max_by_key(|value| value.scheduled_at)
    }

    /// Today's occurrence when its time is still ahead of `now`. Used when a
    /// schedule is saved: a later time point on the same day must be able to
    /// fire even if an earlier time point already consumed today.
    pub fn today_upcoming(
        &self,
        schedule: &Schedule,
        now: DateTime<FixedOffset>,
    ) -> Option<Occurrence> {
        let today = self.zone.local_date(now);
        self.for_date(schedule, today)
            .filter(|value| value.scheduled_at > now)
    }

    pub fn next_after(
        &self,
        schedule: &Schedule,
        now: DateTime<FixedOffset>,
    ) -> Option<Occurrence> {
        let today = self.zone.local_date(now);
        for offset in 0..=2 {
            let date = today + TimeDelta::days(offset);
            if let Some(value) = self.for_date(schedule, date)
                && value.scheduled_at > now
            {
                return Some(value);
            }
        }
        None
    }
}

fn resolve_local<Z: WallTimeZone>(zone: &Z, local: NaiveDateTime) -> Option<DateTime<FixedOffset>> {
    match zone.resolve_local(local) {
        LocalResult::Single(value) => Some(value),
        LocalResult::Ambiguous(first, _second) => Some(first),
        LocalResult::None => {
            for minutes in 1..=180 {
                let candidate = local + TimeDelta::minutes(minutes);
                match zone.resolve_local(candidate) {
                    LocalResult::Single(value) => return Some(value),
                    LocalResult::Ambiguous(first, _second) => return Some(first),
                    LocalResult::None => {}
                }
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LocalTime;
    use chrono::FixedOffset;

    fn schedule(time: &str) -> Schedule {
        Schedule {
            app_id: AppId::UuRemote,
            enabled: true,
            time_local: LocalTime::parse(time).unwrap(),
            effective_from: DateTime::parse_from_rfc3339("2026-12-01T00:00:00+08:00").unwrap(),
        }
    }

    fn offset() -> FixedOffset {
        FixedOffset::east_opt(8 * 3600).unwrap()
    }

    #[test]
    fn occurrence_uses_the_local_date_not_the_completion_date() {
        let calculator = OccurrenceCalculator::new(offset());
        let value = calculator
            .for_date(
                &schedule("23:50"),
                NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
            )
            .unwrap();
        let now = DateTime::parse_from_rfc3339("2026-12-14T00:10:00+08:00").unwrap();

        assert_eq!(
            value.occurrence_date,
            NaiveDate::from_ymd_opt(2026, 12, 13).unwrap()
        );
        assert!(value.is_within_catch_up(now));
    }

    #[test]
    fn catch_up_boundary_is_inclusive() {
        let calculator = OccurrenceCalculator::new(offset());
        let value = calculator
            .for_date(
                &schedule("23:00"),
                NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
            )
            .unwrap();
        let edge = value.scheduled_at + CATCH_UP_WINDOW;
        assert!(value.is_within_catch_up(edge));
        assert!(value.is_past_catch_up(edge + TimeDelta::seconds(1)));
    }

    #[test]
    fn latest_due_handles_cross_midnight_without_consuming_today() {
        let calculator = OccurrenceCalculator::new(offset());
        let now = DateTime::parse_from_rfc3339("2026-12-14T00:10:00+08:00").unwrap();
        let value = calculator.latest_due(&schedule("23:50"), now).unwrap();
        assert_eq!(
            value.occurrence_date,
            NaiveDate::from_ymd_opt(2026, 12, 13).unwrap()
        );
    }

    #[test]
    fn next_after_rolls_to_tomorrow_when_today_has_passed() {
        let calculator = OccurrenceCalculator::new(offset());
        let now = DateTime::parse_from_rfc3339("2026-12-13T23:30:00+08:00").unwrap();
        let value = calculator.next_after(&schedule("23:00"), now).unwrap();
        assert_eq!(
            value.occurrence_date,
            NaiveDate::from_ymd_opt(2026, 12, 14).unwrap()
        );
    }

    #[test]
    fn today_upcoming_only_matches_a_later_time_point_today() {
        let calculator = OccurrenceCalculator::new(offset());
        let saved_at = DateTime::parse_from_rfc3339("2026-12-13T22:13:00+08:00").unwrap();
        let value = calculator
            .today_upcoming(&schedule("23:00"), saved_at)
            .unwrap();
        assert_eq!(
            value.occurrence_date,
            NaiveDate::from_ymd_opt(2026, 12, 13).unwrap()
        );
        assert_eq!(
            value.scheduled_at,
            DateTime::parse_from_rfc3339("2026-12-13T23:00:00+08:00").unwrap()
        );
        assert!(
            calculator
                .today_upcoming(&schedule("22:13"), saved_at)
                .is_none()
        );
        assert!(
            calculator
                .today_upcoming(&schedule("14:00"), saved_at)
                .is_none()
        );
    }
}
