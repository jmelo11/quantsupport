use crate::time::calendars::traits::IsCalendar;
use crate::utils::errors::{QSError, Result};

use super::calendar::Calendar;
use super::calendars::nullcalendar::NullCalendar;
use super::date::Date;
use super::enums::{BusinessDayConvention, DateGenerationRule, Frequency, TimeUnit, Weekday};
use super::imm::IMM;
use super::period::Period;

/// Finds the next twentieth on or after the date, respecting any IMM-month restriction.
fn next_twentieth(date: Date, rule: DateGenerationRule) -> Date {
    let mut result = Date::new(date.year(), date.month(), 20);
    if result < date {
        result = result + Period::new(1, TimeUnit::Months);
    }
    if rule == DateGenerationRule::TwentiethIMM
        || rule == DateGenerationRule::OldCDS
        || rule == DateGenerationRule::CDS
        || rule == DateGenerationRule::CDS2015
    {
        let month = result.month();
        if !month.is_multiple_of(3) {
            let months_to_shift = match month % 3 {
                0 => 3_i32,
                1 => 2_i32,
                2 => 1_i32,
                _ => unreachable!(),
            };
            result = result + Period::new(months_to_shift, TimeUnit::Months);
        }
    }
    result
}

/// Finds the previous twentieth on or before the date, respecting any IMM-month restriction.
fn previous_twentieth(date: Date, rule: DateGenerationRule) -> Date {
    let mut result = Date::new(date.year(), date.month(), 20);
    if result > date {
        result = result - Period::new(1, TimeUnit::Months);
    }
    if rule == DateGenerationRule::TwentiethIMM
        || rule == DateGenerationRule::OldCDS
        || rule == DateGenerationRule::CDS
        || rule == DateGenerationRule::CDS2015
    {
        let month = result.month();
        if !month.is_multiple_of(3) {
            let months_to_shift = match month % 3 {
                0 => 3_i32,
                1 => 2_i32,
                2 => 1_i32,
                _ => unreachable!(),
            };
            result = result - Period::new(months_to_shift, TimeUnit::Months);
        }
    }
    result
}

/// A [`Schedule`] is a sequence of dates defined by an effective date, a termination date and
/// a tenor.
///
/// ## Fields
/// * `tenor` - The [`Period`] tenor of the schedule
/// * `calendar` - The [`Calendar`] used for date adjustments
/// * `convention` - The [`BusinessDayConvention`] applied to intermediate dates
/// * `termination_date_convention` - The [`BusinessDayConvention`] applied to the termination date
/// * `rule` - The [`DateGenerationRule`] controlling how dates are generated
/// * `end_of_month` - Whether to enforce end-of-month convention
/// * `first_date` - The first date of the schedule
/// * `next_to_last_date` - The next-to-last date of the schedule
/// * `dates` - The generated [`Date`] sequence
/// * `is_regular` - Whether each period in the schedule is regular
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    tenor: Period,
    calendar: Calendar,
    convention: BusinessDayConvention,
    termination_date_convention: BusinessDayConvention,
    rule: DateGenerationRule,
    end_of_month: bool,
    first_date: Date,
    next_to_last_date: Date,
    dates: Vec<Date>,
    is_regular: Vec<bool>,
}

impl Schedule {
    /// Creates an empty [`Schedule`] with default values.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            tenor: Period::empty(),
            calendar: Calendar::NullCalendar(NullCalendar::new()),
            convention: BusinessDayConvention::Unadjusted,
            termination_date_convention: BusinessDayConvention::Unadjusted,
            rule: DateGenerationRule::Backward,
            end_of_month: false,
            first_date: Date::empty(),
            next_to_last_date: Date::empty(),
            dates: Vec::new(),
            is_regular: Vec::new(),
        }
    }

    /// Returns a reference to the [`Date`] vector of the schedule.
    #[must_use]
    pub const fn dates(&self) -> &Vec<Date> {
        &self.dates
    }

    /// Returns a reference to the regularity vector of the schedule.
    #[must_use]
    pub const fn is_regular(&self) -> &Vec<bool> {
        &self.is_regular
    }

    /// Returns the [`Period`] tenor of the schedule.
    #[must_use]
    pub const fn tenor(&self) -> Period {
        self.tenor
    }

    /// Returns the [`Calendar`] of the schedule.
    #[must_use]
    pub const fn calendar(&self) -> &Calendar {
        &self.calendar
    }

    /// Returns the [`BusinessDayConvention`] of the schedule.
    #[must_use]
    pub const fn convention(&self) -> BusinessDayConvention {
        self.convention
    }

    /// Returns the termination date [`BusinessDayConvention`].
    #[must_use]
    pub const fn termination_date_convention(&self) -> BusinessDayConvention {
        self.termination_date_convention
    }

    /// Returns the [`DateGenerationRule`] of the schedule.
    #[must_use]
    pub const fn rule(&self) -> DateGenerationRule {
        self.rule
    }

    /// Returns the end of month flag of the schedule.
    #[must_use]
    pub const fn end_of_month(&self) -> bool {
        self.end_of_month
    }

    /// Returns the first [`Date`] of the schedule.
    #[must_use]
    pub const fn first_date(&self) -> Date {
        self.first_date
    }

    /// Returns the next-to-last [`Date`] of the schedule.
    #[must_use]
    pub const fn next_to_last_date(&self) -> Date {
        self.next_to_last_date
    }
}

/// Builder for a [`Schedule`].
///
/// Use the fluent API to configure dates, tenor, calendar and conventions,
/// then call [`MakeSchedule::build`] to produce a [`Schedule`].
///
/// ## Example
///
/// ```
/// use quantsupport::time::schedule::MakeSchedule;
/// use quantsupport::time::date::Date;
/// use quantsupport::time::period::Period;
/// use quantsupport::time::enums::TimeUnit;
///
/// let from = Date::new(2022, 1, 1);
/// let to = Date::new(2022, 6, 1);
/// let tenor = Period::new(1, TimeUnit::Months);
///
/// let schedule = MakeSchedule::new(from, to).with_tenor(tenor).build().unwrap();
///
/// let dates = vec![
///    Date::new(2022, 1, 1),
///    Date::new(2022, 2, 1),
///    Date::new(2022, 3, 1),
///    Date::new(2022, 4, 1),
///    Date::new(2022, 5, 1),
///    Date::new(2022, 6, 1),
/// ];
///
/// assert_eq!(schedule.dates(), &dates);
/// ```
pub struct MakeSchedule {
    effective_date: Date,
    termination_date: Date,
    tenor: Period,
    calendar: Calendar,
    convention: BusinessDayConvention,
    termination_date_convention: BusinessDayConvention,
    rule: DateGenerationRule,
    end_of_month: bool,
    first_date: Date,
    next_to_last_date: Date,
    is_regular: Vec<bool>,
    dates: Vec<Date>,
}

/// Constructor, setters and getters.
impl MakeSchedule {
    /// Creates a new [`MakeSchedule`] with the given effective and termination [`Date`]s.
    #[allow(clippy::missing_const_for_fn)]
    #[must_use]
    pub fn new(from: Date, to: Date) -> Self {
        Self {
            effective_date: from,
            termination_date: to,
            tenor: Period::empty(),
            calendar: Calendar::NullCalendar(NullCalendar::new()),
            convention: BusinessDayConvention::Unadjusted,
            termination_date_convention: BusinessDayConvention::Unadjusted,
            rule: DateGenerationRule::Backward,
            end_of_month: false,
            first_date: Date::empty(),
            next_to_last_date: Date::empty(),
            dates: Vec::new(),
            is_regular: Vec::new(),
        }
    }

    /// Sets the [`Period`] tenor.
    #[must_use]
    pub const fn with_tenor(mut self, tenor: Period) -> Self {
        self.tenor = tenor;
        self
    }

    /// Sets the tenor from a [`Frequency`].
    ///
    /// # Panics
    /// Panics if `frequency` is [`Frequency::OtherFrequency`], which cannot
    /// be converted to a [`Period`].
    #[must_use]
    pub fn with_frequency(mut self, frequency: Frequency) -> Self {
        self.tenor =
            Period::from_frequency(frequency).unwrap_or_else(|| panic!("Invalid frequency"));
        self
    }

    /// Sets the [`Calendar`] used for date adjustments.
    #[must_use]
    pub fn with_calendar(mut self, calendar: Calendar) -> Self {
        self.calendar = calendar;
        self
    }

    /// Sets the [`BusinessDayConvention`] for intermediate dates.
    #[must_use]
    pub const fn with_convention(mut self, convention: BusinessDayConvention) -> Self {
        self.convention = convention;
        self
    }

    /// Sets the [`BusinessDayConvention`] for the termination date.
    #[must_use]
    pub const fn with_termination_date_convention(
        mut self,
        termination_date_convention: BusinessDayConvention,
    ) -> Self {
        self.termination_date_convention = termination_date_convention;
        self
    }

    /// Sets the [`DateGenerationRule`].
    #[must_use]
    pub const fn with_rule(mut self, rule: DateGenerationRule) -> Self {
        self.rule = rule;
        self
    }

    /// Sets the [`DateGenerationRule`] to [`DateGenerationRule::Forward`].
    #[must_use]
    pub const fn forwards(mut self) -> Self {
        self.rule = DateGenerationRule::Forward;
        self
    }

    /// Sets the [`DateGenerationRule`] to [`DateGenerationRule::Backward`].
    #[must_use]
    pub const fn backwards(mut self) -> Self {
        self.rule = DateGenerationRule::Backward;
        self
    }

    /// Sets the end of month flag.
    #[must_use]
    pub const fn end_of_month(mut self, flag: bool) -> Self {
        self.end_of_month = flag;
        self
    }

    /// Sets the first [`Date`] of the schedule (stub anchor).
    #[must_use]
    pub const fn with_first_date(mut self, first_date: Date) -> Self {
        self.first_date = first_date;
        self
    }

    /// Sets the next-to-last [`Date`] of the schedule (stub anchor).
    #[must_use]
    pub const fn with_next_to_last_date(mut self, next_to_last_date: Date) -> Self {
        self.next_to_last_date = next_to_last_date;
        self
    }
}

/// [`MakeSchedule`] build method.
impl MakeSchedule {
    /// Builds and returns a [`Schedule`] from the current configuration.
    ///
    /// # Errors
    /// Returns an error if the configuration is inconsistent, such as an invalid tenor,
    /// incompatible first or next-to-last dates, or an end-of-month convention that
    /// conflicts with the selected date generation rule.
    pub fn build(mut self) -> Result<Schedule> {
        self.validate_conventions()?;
        let anchor = self.generate_dates()?;
        self.adjust_dates(anchor);
        self.reconcile_endpoints();

        Ok(Schedule {
            tenor: self.tenor,
            calendar: self.calendar,
            convention: self.convention,
            termination_date_convention: self.termination_date_convention,
            rule: self.rule,
            end_of_month: self.end_of_month,
            first_date: self.first_date,
            next_to_last_date: self.next_to_last_date,
            dates: self.dates,
            is_regular: self.is_regular,
        })
    }

    fn validate_conventions(&mut self) -> Result<()> {
        if self.tenor.length() < 0 {
            return Err(QSError::MakeScheduleErr(format!(
                "non positive tenor ({tenor_length})",
                tenor_length = self.tenor.length()
            )));
        }
        if self.tenor.length() == 0 {
            self.rule = DateGenerationRule::Zero;
        }

        // A first stub can end at maturity. A final stub must start before it.
        self.validate_stub_date(
            "first",
            self.first_date,
            self.first_date > self.termination_date,
        )?;
        self.validate_stub_date(
            "next to last",
            self.next_to_last_date,
            self.next_to_last_date >= self.termination_date,
        )?;

        if self.end_of_month
            && !matches!(
                self.rule,
                DateGenerationRule::Zero
                    | DateGenerationRule::Backward
                    | DateGenerationRule::Forward
            )
        {
            return Err(QSError::MakeScheduleErr(
                "endOfMonth convention incompatible with date generation rule".into(),
            ));
        }
        Ok(())
    }

    fn validate_stub_date(&self, label: &str, date: Date, beyond_limit: bool) -> Result<()> {
        if date == Date::empty() {
            return Ok(());
        }
        match self.rule {
            DateGenerationRule::Backward | DateGenerationRule::Forward => {
                if date <= self.effective_date || beyond_limit {
                    return Err(QSError::MakeScheduleErr(format!(
                        "{label} date out of effective-termination date range"
                    )));
                }
            }
            DateGenerationRule::ThirdWednesday => {
                if !IMM::is_imm_date(date, false) {
                    return Err(QSError::MakeScheduleErr(format!(
                        "{label} date is not an IMM date"
                    )));
                }
            }
            DateGenerationRule::Zero
            | DateGenerationRule::Twentieth
            | DateGenerationRule::TwentiethIMM
            | DateGenerationRule::OldCDS
            | DateGenerationRule::CDS
            | DateGenerationRule::CDS2015
            | DateGenerationRule::ThirdWednesdayInclusive => {
                return Err(QSError::MakeScheduleErr(format!(
                    "{label} date incompatible with date generation rule"
                )));
            }
        }
        Ok(())
    }

    // Return the anchor used for the end-of-month test, including explicit stubs.
    fn generate_dates(&mut self) -> Result<Date> {
        match self.rule {
            DateGenerationRule::Zero => {
                self.tenor = Period::new(0, TimeUnit::Years);
                self.dates.push(self.effective_date);
                self.dates.push(self.termination_date);
                self.is_regular.push(true);
                Ok(Date::empty())
            }
            DateGenerationRule::Backward => self.generate_backward(),
            DateGenerationRule::Twentieth
            | DateGenerationRule::TwentiethIMM
            | DateGenerationRule::ThirdWednesday
            | DateGenerationRule::ThirdWednesdayInclusive
            | DateGenerationRule::OldCDS
            | DateGenerationRule::CDS
            | DateGenerationRule::CDS2015
            | DateGenerationRule::Forward => self.generate_forward(),
        }
    }

    fn generate_backward(&mut self) -> Result<Date> {
        let null_calendar = Calendar::NullCalendar(NullCalendar::new());
        let mut periods = 1;
        self.dates.push(self.termination_date);

        let mut anchor = self.termination_date;
        if self.next_to_last_date != Date::empty() {
            self.dates.insert(0, self.next_to_last_date);
            let candidate = null_calendar.advance(
                anchor,
                self.tenor * -periods,
                Some(self.convention),
                self.end_of_month,
            )?;
            self.is_regular
                .insert(0, candidate == self.next_to_last_date);
            anchor = self.next_to_last_date;
        }

        let exit_date = if self.first_date == Date::empty() {
            self.effective_date
        } else {
            self.first_date
        };

        loop {
            let candidate = null_calendar.advance(
                anchor,
                self.tenor * -periods,
                Some(self.convention),
                self.end_of_month,
            )?;
            if candidate < exit_date {
                if self.first_date != Date::empty()
                    && (self.calendar.adjust(self.dates[0], Some(self.convention))
                        != self.calendar.adjust(self.first_date, Some(self.convention)))
                {
                    self.dates.insert(0, self.first_date);
                    self.is_regular.insert(0, false);
                }
                break;
            }
            // Skip duplicates after business-day adjustment.
            if self.calendar.adjust(self.dates[0], Some(self.convention))
                != self.calendar.adjust(candidate, Some(self.convention))
            {
                self.dates.insert(0, candidate);
                self.is_regular.insert(0, true);
            }
            periods += 1;
        }

        if self.calendar.adjust(self.dates[0], Some(self.convention))
            != self
                .calendar
                .adjust(self.effective_date, Some(self.convention))
        {
            self.dates.insert(0, self.effective_date);
            self.is_regular.insert(0, false);
        }
        Ok(anchor)
    }

    fn forward_anchor(&mut self) -> Result<Date> {
        if self.rule == DateGenerationRule::CDS || self.rule == DateGenerationRule::CDS2015 {
            let previous_roll = previous_twentieth(self.effective_date, self.rule);
            if self.calendar.adjust(previous_roll, Some(self.convention)) > self.effective_date {
                self.dates
                    .push(previous_roll - Period::new(3, TimeUnit::Months));
                self.is_regular.push(true);
            }
            self.dates.push(previous_roll);
        } else {
            self.dates.push(self.effective_date);
        }

        let mut anchor = *self
            .dates
            .last()
            .ok_or_else(|| QSError::MakeScheduleErr("Schedule dates are empty".into()))?;

        if self.first_date != Date::empty() {
            self.dates.push(self.first_date);
            let candidate = self.calendar.advance(
                anchor,
                self.tenor,
                Some(self.convention),
                self.end_of_month,
            )?;
            self.is_regular.push(candidate == self.first_date);
            anchor = self.first_date;
        } else if self.rolls_on_twentieth() {
            let mut next_roll = next_twentieth(self.effective_date, self.rule);
            if self.rule == DateGenerationRule::OldCDS {
                // The minimum stub is measured in calendar days.
                let stub_days = 30;
                if next_roll - self.effective_date < stub_days {
                    // +1 will skip this one and get the next
                    next_roll = next_twentieth(next_roll + 1, self.rule);
                }
            }
            if next_roll != self.effective_date {
                self.dates.push(next_roll);
                self.is_regular.push(
                    self.rule == DateGenerationRule::CDS
                        || self.rule == DateGenerationRule::CDS2015,
                );
                anchor = next_roll;
            }
        }

        Ok(anchor)
    }

    fn generate_forward(&mut self) -> Result<Date> {
        let null_calendar = Calendar::NullCalendar(NullCalendar::new());
        let mut periods = 1;
        let anchor = self.forward_anchor()?;
        let exit_date = if self.next_to_last_date == Date::empty() {
            self.termination_date
        } else {
            self.next_to_last_date
        };

        loop {
            let candidate = null_calendar.advance(
                anchor,
                self.tenor * periods,
                Some(self.convention),
                self.end_of_month,
            )?;
            if candidate > exit_date {
                let last_date = *self
                    .dates
                    .last()
                    .ok_or_else(|| QSError::MakeScheduleErr("Schedule dates are empty".into()))?;
                if self.next_to_last_date != Date::empty()
                    && (self.calendar.adjust(last_date, Some(self.convention))
                        != self
                            .calendar
                            .adjust(self.next_to_last_date, Some(self.convention)))
                {
                    self.dates.push(self.next_to_last_date);
                    self.is_regular.push(false);
                }
                break;
            }
            // Skip duplicates after business-day adjustment.
            let last_date = *self
                .dates
                .last()
                .ok_or_else(|| QSError::MakeScheduleErr("Schedule dates are empty".into()))?;
            if self.calendar.adjust(last_date, Some(self.convention))
                != self.calendar.adjust(candidate, Some(self.convention))
            {
                self.dates.push(candidate);
                self.is_regular.push(true);
            }
            periods += 1;
        }

        self.append_termination()?;
        Ok(anchor)
    }

    fn append_termination(&mut self) -> Result<()> {
        let last_date = *self
            .dates
            .last()
            .ok_or_else(|| QSError::MakeScheduleErr("Schedule dates are empty".into()))?;
        if self
            .calendar
            .adjust(last_date, Some(self.termination_date_convention))
            != self.calendar.adjust(
                self.termination_date,
                Some(self.termination_date_convention),
            )
        {
            if self.rolls_on_twentieth() {
                self.dates
                    .push(next_twentieth(self.termination_date, self.rule));
                self.is_regular.push(true);
            } else {
                self.dates.push(self.termination_date);
                self.is_regular.push(false);
            }
        }
        Ok(())
    }

    fn adjust_dates(&mut self, anchor: Date) {
        let last = self.dates.len() - 1;
        if self.rule == DateGenerationRule::ThirdWednesday {
            for date in self.dates.iter_mut().take(last).skip(1) {
                *date = Date::nth_weekday(3, Weekday::Wednesday, date.month(), date.year());
            }
        } else if self.rule == DateGenerationRule::ThirdWednesdayInclusive {
            for date in &mut self.dates {
                *date = Date::nth_weekday(3, Weekday::Wednesday, date.month(), date.year());
            }
        }

        if self.convention != BusinessDayConvention::Unadjusted
            && self.rule != DateGenerationRule::OldCDS
        {
            self.dates[0] = self.calendar.adjust(self.dates[0], Some(self.convention));
        }

        if self.termination_date_convention != BusinessDayConvention::Unadjusted
            && self.rule != DateGenerationRule::CDS
            && self.rule != DateGenerationRule::CDS2015
        {
            let len = self.dates.len();
            self.dates[len - 1] = self
                .calendar
                .adjust(self.dates[len - 1], Some(self.termination_date_convention));
        }

        if self.end_of_month && self.calendar.is_end_of_month(&anchor) {
            if self.convention == BusinessDayConvention::Unadjusted {
                for date in self.dates.iter_mut().take(last).skip(1) {
                    *date = Date::end_of_month(*date);
                }
            } else {
                for date in self.dates.iter_mut().take(last).skip(1) {
                    *date = self.calendar.end_of_month(*date);
                }
            }
        } else {
            for date in self.dates.iter_mut().take(last).skip(1) {
                *date = self.calendar.adjust(*date, Some(self.convention));
            }
        }
    }

    fn reconcile_endpoints(&mut self) {
        if let Some(&last_date) = self.dates.last() {
            let dates_len = self.dates.len();
            if dates_len >= 2 && self.dates[dates_len - 2] >= last_date {
                let is_regular_len = self.is_regular.len();
                if self.is_regular.len() >= 2 {
                    self.is_regular[is_regular_len - 2] = self.dates[dates_len - 2] == last_date;
                }
                self.dates[dates_len - 2] = last_date;
                self.dates.pop();
                self.is_regular.pop();
            }
        }

        if self.dates.len() >= 2 && self.dates[1] <= self.dates[0] {
            self.is_regular[1] = self.dates[1] == self.dates[0];
            self.dates[1] = self.dates[0];
            self.dates.remove(0);
            self.is_regular.remove(0);
        }
    }

    const fn rolls_on_twentieth(&self) -> bool {
        matches!(
            self.rule,
            DateGenerationRule::Twentieth
                | DateGenerationRule::TwentiethIMM
                | DateGenerationRule::OldCDS
                | DateGenerationRule::CDS
                | DateGenerationRule::CDS2015
        )
    }
}

#[cfg(test)]
mod tests {
    use std::vec;

    use crate::time::calendars::target::TARGET;

    use super::*;

    fn allows_end_of_month(period: Period) -> bool {
        period.units() == TimeUnit::Months
            || period.units() == TimeUnit::Years && period >= Period::new(1, TimeUnit::Months)
    }

    #[test]
    fn test_next_twentieth() {
        let date = Date::new(2022, 1, 1);
        let rule = DateGenerationRule::Twentieth;
        let result = next_twentieth(date, rule);
        assert_eq!(result, Date::new(2022, 1, 20));

        let date = Date::new(2022, 1, 1);
        let rule = DateGenerationRule::TwentiethIMM;
        let result = next_twentieth(date, rule);
        assert_eq!(result, Date::new(2022, 3, 20));
    }

    #[test]
    fn test_allows_end_of_month() {
        let period = Period::new(1, TimeUnit::Months);
        let result = allows_end_of_month(period);
        assert!(result);

        let period = Period::new(1, TimeUnit::Years);
        let result = allows_end_of_month(period);
        assert!(result);

        let period = Period::new(1, TimeUnit::Days);
        let result = allows_end_of_month(period);
        assert!(!result);
    }

    #[test]
    fn test_previous_twentieth() {
        let date = Date::new(2022, 1, 1);
        let rule = DateGenerationRule::Twentieth;
        let result = previous_twentieth(date, rule);
        assert_eq!(result, Date::new(2021, 12, 20));

        let date = Date::new(2022, 1, 1);
        let rule = DateGenerationRule::TwentiethIMM;
        let result = previous_twentieth(date, rule);
        assert_eq!(result, Date::new(2021, 12, 20));
    }

    #[test]
    fn test_make_schedule_new() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2022, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let make_schedule = MakeSchedule::new(from, to).with_tenor(tenor);
        assert_eq!(make_schedule.effective_date, from);
        assert_eq!(make_schedule.termination_date, to);
        assert_eq!(make_schedule.tenor, tenor);
        assert_eq!(
            make_schedule.calendar,
            Calendar::NullCalendar(NullCalendar::new())
        );
        assert_eq!(make_schedule.convention, BusinessDayConvention::Unadjusted);
        assert_eq!(
            make_schedule.termination_date_convention,
            BusinessDayConvention::Unadjusted
        );
        assert_eq!(make_schedule.rule, DateGenerationRule::Backward);
        assert!(!make_schedule.end_of_month);
        assert_eq!(make_schedule.first_date, Date::empty());
        assert_eq!(make_schedule.next_to_last_date, Date::empty());
        assert_eq!(make_schedule.dates, Vec::new());
    }

    #[test]
    fn test_make_schedule_with_frequency() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2022, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let frequency = Frequency::Semiannual;
        let make_schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .with_frequency(frequency);
        assert_eq!(make_schedule.tenor, Period::new(6, TimeUnit::Months));
    }

    #[test]
    fn test_make_schedule_with_calendar() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2022, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let calendar = Calendar::NullCalendar(NullCalendar::new());
        let make_schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .with_calendar(calendar);
        assert_eq!(
            make_schedule.calendar,
            Calendar::NullCalendar(NullCalendar::new())
        );
    }

    #[test]
    fn test_make_schedule_with_convention() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2022, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let convention = BusinessDayConvention::Unadjusted;
        let make_schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .with_convention(convention);
        assert_eq!(make_schedule.convention, BusinessDayConvention::Unadjusted);
    }

    #[test]
    fn test_make_schedule_with_termination_date_convention() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2022, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let termination_date_convention = BusinessDayConvention::Unadjusted;
        let make_schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .with_termination_date_convention(termination_date_convention);
        assert_eq!(
            make_schedule.termination_date_convention,
            BusinessDayConvention::Unadjusted
        );
    }

    #[test]
    fn test_make_schedule_with_rule() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2022, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let rule = DateGenerationRule::Backward;
        let make_schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .with_rule(rule);
        assert_eq!(make_schedule.rule, DateGenerationRule::Backward);
    }

    #[test]
    fn test_make_schedule_forwards() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2022, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let make_schedule = MakeSchedule::new(from, to).with_tenor(tenor).forwards();
        assert_eq!(make_schedule.rule, DateGenerationRule::Forward);
    }

    #[test]
    fn test_make_schedule_backwards() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2022, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let make_schedule = MakeSchedule::new(from, to).with_tenor(tenor).backwards();
        assert_eq!(make_schedule.rule, DateGenerationRule::Backward);
    }

    #[test]
    fn test_make_schedule_end_of_month() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2022, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let make_schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .end_of_month(true);
        assert!(make_schedule.end_of_month);
    }

    #[test]
    fn test_make_schedule_with_first_date() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2023, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let first_date = Date::new(2022, 2, 1);
        let make_schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .with_first_date(first_date);
        assert_eq!(make_schedule.first_date, Date::new(2022, 2, 1));
    }

    #[test]
    fn test_make_schedule_with_next_to_last_date() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2023, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let next_to_last_date = Date::new(2023, 2, 1);
        let make_schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .with_next_to_last_date(next_to_last_date);
        assert_eq!(make_schedule.next_to_last_date, Date::new(2023, 2, 1));
    }

    #[test]
    fn test_make_simple_schedule_build() -> Result<()> {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2023, 3, 1);
        // monthly
        let tenor = Period::new(1, TimeUnit::Months);
        let schedule = MakeSchedule::new(from, to).with_tenor(tenor).build()?;

        let dates = vec![
            Date::new(2022, 1, 1),
            Date::new(2022, 2, 1),
            Date::new(2022, 3, 1),
            Date::new(2022, 4, 1),
            Date::new(2022, 5, 1),
            Date::new(2022, 6, 1),
            Date::new(2022, 7, 1),
            Date::new(2022, 8, 1),
            Date::new(2022, 9, 1),
            Date::new(2022, 10, 1),
            Date::new(2022, 11, 1),
            Date::new(2022, 12, 1),
            Date::new(2023, 1, 1),
            Date::new(2023, 2, 1),
            Date::new(2023, 3, 1),
        ];
        assert_eq!(schedule.dates, dates);

        // quarterly
        let tenor = Period::new(3, TimeUnit::Months);
        let schedule = MakeSchedule::new(from, to).with_tenor(tenor).build()?;

        let dates = vec![
            Date::new(2022, 1, 1),
            Date::new(2022, 3, 1),
            Date::new(2022, 6, 1),
            Date::new(2022, 9, 1),
            Date::new(2022, 12, 1),
            Date::new(2023, 3, 1),
        ];
        assert_eq!(schedule.dates, dates);

        // semiannual
        let tenor = Period::new(6, TimeUnit::Months);
        let schedule = MakeSchedule::new(from, to).with_tenor(tenor).build()?;

        let dates = vec![
            Date::new(2022, 1, 1),
            Date::new(2022, 3, 1),
            Date::new(2022, 9, 1),
            Date::new(2023, 3, 1),
        ];

        assert_eq!(schedule.dates, dates);

        // annual
        let tenor = Period::new(1, TimeUnit::Years);
        let schedule = MakeSchedule::new(from, to).with_tenor(tenor).build()?;

        let dates = vec![
            Date::new(2022, 1, 1),
            Date::new(2022, 3, 1),
            Date::new(2023, 3, 1),
        ];

        assert_eq!(schedule.dates, dates);

        Ok(())
    }

    #[test]
    fn test_daily_schedule() -> Result<()> {
        let from = Date::new(2012, 1, 17);
        let to = Date::new(2012, 1, 24);
        let tenor = Period::new(1, TimeUnit::Days);

        let schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .with_calendar(Calendar::TARGET(TARGET::new()))
            .with_convention(BusinessDayConvention::Preceding)
            .build()?;

        let expected = vec![
            Date::new(2012, 1, 17),
            Date::new(2012, 1, 18),
            Date::new(2012, 1, 19),
            Date::new(2012, 1, 20),
            Date::new(2012, 1, 23),
            Date::new(2012, 1, 24),
        ];

        assert_eq!(schedule.dates, expected);

        Ok(())
    }

    #[test]
    fn test_make_schedule_with_end_of_month() {
        let from = Date::new(2022, 1, 31);
        let to = Date::new(2022, 3, 31);
        let tenor = Period::new(1, TimeUnit::Months);
        let make_schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .end_of_month(true);
        assert!(make_schedule.end_of_month);
    }

    #[test]
    fn test_dates_past_end_date_with_eom_adjustment() -> Result<()> {
        let from = Date::new(2013, 3, 28);
        let to = Date::new(2015, 3, 30);
        let tenor = Period::new(1, TimeUnit::Years);
        let calendar = Calendar::TARGET(TARGET::new());
        let convention = BusinessDayConvention::Unadjusted;
        let termination_date_convention = BusinessDayConvention::Unadjusted;
        let end_of_month = true;
        let schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .with_calendar(calendar)
            .with_convention(convention)
            .with_termination_date_convention(termination_date_convention)
            .forwards()
            .end_of_month(end_of_month)
            .build()?;

        let expected = vec![
            Date::new(2013, 3, 28),
            Date::new(2014, 3, 31),
            Date::new(2015, 3, 30),
        ];

        assert_eq!(schedule.dates, expected);

        Ok(())
    }

    #[test]
    fn test_dates_same_as_end_date_with_eom_adjustment() -> Result<()> {
        let from = Date::new(2013, 3, 28);
        let to = Date::new(2015, 3, 31);
        let tenor = Period::new(1, TimeUnit::Years);
        let calendar = Calendar::TARGET(TARGET::new());
        let convention = BusinessDayConvention::Unadjusted;
        let termination_date_convention = BusinessDayConvention::Unadjusted;
        let end_of_month = true;
        let schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .with_calendar(calendar)
            .with_convention(convention)
            .with_termination_date_convention(termination_date_convention)
            .forwards()
            .end_of_month(end_of_month)
            .build()?;

        let expected = vec![
            Date::new(2013, 3, 28),
            Date::new(2014, 3, 31),
            Date::new(2015, 3, 31),
        ];

        assert_eq!(schedule.dates, expected);

        Ok(())
    }

    #[test]
    fn test_schedule_with_first_date() {
        let from = Date::new(2022, 1, 1);
        let to = Date::new(2024, 3, 1);
        let tenor = Period::new(1, TimeUnit::Months);
        let first_date = Date::new(2022, 4, 1);
        let schedule = MakeSchedule::new(from, to)
            .with_tenor(tenor)
            .with_first_date(first_date)
            .build()
            .unwrap_or_else(|e| panic!("schedule build should succeed: {e}"));
        let dates = schedule.dates();
        assert_eq!(dates[0], from);
        assert_eq!(dates[1], first_date);
    }

    #[test]
    fn explicit_stubs_preserve_regularity_in_both_directions() -> Result<()> {
        for rule in [DateGenerationRule::Forward, DateGenerationRule::Backward] {
            let schedule = MakeSchedule::new(Date::new(2025, 1, 2), Date::new(2025, 4, 25))
                .with_tenor(Period::new(1, TimeUnit::Months))
                .with_rule(rule)
                .with_first_date(Date::new(2025, 1, 15))
                .with_next_to_last_date(Date::new(2025, 4, 15))
                .with_calendar(Calendar::TARGET(TARGET::new()))
                .with_convention(BusinessDayConvention::Following)
                .build()?;
            assert_eq!(
                schedule.dates,
                vec![
                    Date::new(2025, 1, 2),
                    Date::new(2025, 1, 15),
                    Date::new(2025, 2, 17),
                    Date::new(2025, 3, 17),
                    Date::new(2025, 4, 15),
                    Date::new(2025, 4, 25),
                ]
            );
            assert_eq!(schedule.is_regular, vec![false, true, true, true, false]);
        }
        Ok(())
    }

    #[test]
    fn old_cds_skips_the_twentieth_within_thirty_calendar_days() -> Result<()> {
        let schedule = MakeSchedule::new(Date::new(2025, 3, 1), Date::new(2025, 8, 1))
            .with_rule(DateGenerationRule::OldCDS)
            .with_tenor(Period::new(3, TimeUnit::Months))
            .with_calendar(Calendar::TARGET(TARGET::new()))
            .with_convention(BusinessDayConvention::Following)
            .build()?;
        assert_eq!(
            schedule.dates,
            vec![
                Date::new(2025, 3, 1),
                Date::new(2025, 6, 20),
                Date::new(2025, 9, 20),
            ]
        );
        assert_eq!(schedule.is_regular, vec![false, true]);
        Ok(())
    }
}
