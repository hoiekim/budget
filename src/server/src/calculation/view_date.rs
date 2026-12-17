//! `ViewDate` (`src/client/common/utils/date.ts`): a month or a year, held as
//! its last millisecond in local time.

use crate::js::JsDate;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interval {
    Year,
    Month,
}

impl Interval {
    pub fn parse(text: &str) -> Option<Interval> {
        match text {
            "year" => Some(Interval::Year),
            "month" => Some(Interval::Month),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ViewDate {
    date: JsDate,
    interval: Interval,
}

impl ViewDate {
    /// `new ViewDate(interval, date)`: the period holding `date`.
    pub fn new(interval: Interval, date: JsDate) -> ViewDate {
        let mut view = ViewDate { date, interval };
        view.land(1);
        view
    }

    /// `getEndDate()`.
    pub fn end_date(&self) -> JsDate {
        self.date
    }

    pub fn interval(&self) -> Interval {
        self.interval
    }

    /// `next(1)`.
    pub fn step_forward(&mut self) -> &mut ViewDate {
        self.land(2);
        self
    }

    /// `previous(1)`.
    pub fn step_back(&mut self) -> &mut ViewDate {
        self.land(0);
        self
    }

    /// The period ending before the first day of the month (or year) `offset`
    /// periods after the one holding the date, step by step as the
    /// TypeScript sets each field: `current()` is 1, `next()` 2, `previous()` 0.
    fn land(&mut self, offset: i64) {
        let date = self.date;
        if !date.is_valid() {
            return;
        }
        let (year, month, day) = (date.get_full_year(), date.get_month(), date.get_date());
        let start = JsDate::from_local_ymd(year, month, day).set_date(1);
        let start = match self.interval {
            Interval::Year => start.set_month(0).set_full_year(year + offset),
            Interval::Month => start.set_month(month + offset),
        };
        self.date = start.set_milliseconds(-1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::date::{get_date_string, local_date};

    fn end(view: &ViewDate) -> String {
        let date = view.end_date();
        format!("{} {:02}:{:02}:{:02}.{:03}", get_date_string(date), date.get_hours(), date.get_minutes(), date.get_seconds(), date.get_milliseconds())
    }

    #[test]
    fn a_month_ends_at_its_last_millisecond() {
        let view = ViewDate::new(Interval::Month, local_date("2026-02-14"));
        assert_eq!(end(&view), "2026-02-28 23:59:59.999");
        let mut next = view;
        next.step_forward();
        assert_eq!(end(&next), "2026-03-31 23:59:59.999");
        let mut previous = view;
        previous.step_back();
        assert_eq!(end(&previous), "2026-01-31 23:59:59.999");
    }

    #[test]
    fn a_year_ends_on_december_31() {
        let mut view = ViewDate::new(Interval::Year, local_date("2024-07-01"));
        assert_eq!(end(&view), "2024-12-31 23:59:59.999");
        view.step_forward();
        assert_eq!(end(&view), "2025-12-31 23:59:59.999");
        view.step_back();
        view.step_back();
        assert_eq!(end(&view), "2023-12-31 23:59:59.999");
    }

    #[test]
    fn an_end_date_stays_in_its_own_period() {
        let mut view = ViewDate::new(Interval::Month, local_date("2026-12-31"));
        let again = ViewDate::new(Interval::Month, view.end_date());
        assert_eq!(end(&again), end(&view));
        view.step_forward();
        assert_eq!(end(&view), "2027-01-31 23:59:59.999");
    }

    #[test]
    fn an_invalid_date_stays_invalid() {
        let mut view = ViewDate::new(Interval::Month, JsDate::INVALID);
        view.step_forward();
        assert!(!view.end_date().is_valid());
    }
}
