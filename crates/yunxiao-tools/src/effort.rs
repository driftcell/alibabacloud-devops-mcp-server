use std::collections::{BTreeMap, BTreeSet, HashMap};

use askama::Template;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::{Timestamp, ZonedDateTime, civil::Date, tz::TimeZone};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use yunxiao_client::{ApiContext, ClientError, EffortRecord, YunxiaoClient};

use crate::{RenderMarkdown, ResponseFormat};

const CONCURRENCY: usize = 4;
const TIMEZONE: &str = "Asia/Shanghai";

#[derive(Clone)]
pub struct EffortTools {
    client: YunxiaoClient,
}

impl EffortTools {
    pub fn new(client: YunxiaoClient) -> Self {
        Self { client }
    }

    pub async fn monthly(
        &self,
        context: &ApiContext,
        args: EffortMonthlyArgs,
    ) -> Result<EffortMonthly, EffortError> {
        let today = ZonedDateTime::now().with_time_zone(shanghai()?).date();
        let range = MonthRange::new(args.month.as_deref(), today)?;
        let organization_id = if context.site().is_central() {
            match args.organization_id {
                Some(organization_id) => Some(organization_id),
                None => Some(
                    self.client
                        .current_user(context)
                        .await?
                        .last_organization
                        .ok_or(EffortError::MissingOrganization)?,
                ),
            }
        } else {
            None
        };

        let records = self
            .client
            .list_current_user_effort_records(
                context,
                organization_id.as_deref(),
                &range.first.to_string(),
                &range.next_month.to_string(),
            )
            .await?;
        let mut grouped = BTreeMap::<Date, Vec<EffortRecord>>::new();
        for record in records {
            let (date, _) = local_datetime(record.gmt_start)?;
            if date >= range.first && date <= range.end {
                grouped.entry(date).or_default().push(record);
            }
        }

        let detailed = args.format.is_detailed();
        let workitems = if detailed {
            self.load_workitems(context, organization_id.as_deref(), &grouped).await?
        } else {
            HashMap::new()
        };
        let mut days = Vec::with_capacity(range.days.len());
        let mut total_hours = 0.0;
        let mut record_count = 0_usize;

        for date in range.days {
            let records = grouped.remove(&date).unwrap_or_default();
            let day_record_count = records.len();
            let day_hours = round_hours(records.iter().map(|record| record.actual_time).sum());
            total_hours += day_hours;
            record_count += day_record_count;
            let records = if detailed {
                records
                    .into_iter()
                    .map(|record| EffortRecordView::new(record, &workitems))
                    .collect::<Result<_, _>>()?
            } else {
                Vec::new()
            };
            days.push(EffortDay {
                date: date.to_string(),
                total_hours: day_hours,
                record_count: day_record_count,
                records,
            });
        }

        Ok(EffortMonthly {
            month: range.month,
            start_date: range.first.to_string(),
            end_date: range.end.to_string(),
            timezone: TIMEZONE,
            through_today: range.through_today,
            format: args.format,
            total_hours: round_hours(total_hours),
            record_count,
            days,
        })
    }

    async fn load_workitems(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        grouped: &BTreeMap<Date, Vec<EffortRecord>>,
    ) -> Result<HashMap<String, WorkItemRef>, EffortError> {
        let ids = grouped
            .values()
            .flatten()
            .map(|record| record.workitem_id.clone())
            .collect::<BTreeSet<_>>();
        let mut pending = Vec::with_capacity(ids.len());
        for id in ids {
            pending.push(async move {
                self.client.get_workitem(context, organization_id, &id).await.map(|item| {
                    (
                        id.clone(),
                        WorkItemRef { serial_number: item.serial_number, subject: item.subject },
                    )
                })
            });
        }

        let mut workitems = HashMap::new();
        let mut requests = stream::iter(pending).buffer_unordered(CONCURRENCY);
        while let Some((id, item)) = requests.try_next().await? {
            workitems.insert(id, item);
        }
        Ok(workitems)
    }
}

struct MonthRange {
    month: String,
    first: Date,
    end: Date,
    next_month: Date,
    through_today: bool,
    days: Vec<Date>,
}

impl MonthRange {
    fn new(month: Option<&str>, today: Date) -> Result<Self, EffortError> {
        let current_month = Date::new(today.year(), today.month(), 1)?;
        let first = match month {
            Some(month) => Date::strptime("%Y-%m-%d", format!("{month}-01"))?,
            None => current_month,
        };
        if first > current_month {
            return Err(EffortError::FutureMonth);
        }
        let next_month = if first.month() == 12 {
            Date::new(first.year() + 1, 1, 1)?
        } else {
            Date::new(first.year(), first.month() + 1, 1)?
        };
        let through_today = first == current_month;
        let mut days = Vec::new();
        let mut cursor = first;
        while cursor < next_month && cursor <= today {
            days.push(cursor);
            cursor = cursor.tomorrow()?;
        }
        let end = *days.last().ok_or(EffortError::EmptyMonth)?;
        Ok(Self {
            month: first.to_string()[..7].to_owned(),
            first,
            end,
            next_month,
            through_today,
            days,
        })
    }
}

fn shanghai() -> Result<TimeZone, jiff::Error> {
    TimeZone::get(TIMEZONE)
}

fn local_datetime(milliseconds: i64) -> Result<(Date, String), jiff::Error> {
    let zoned = Timestamp::from_millisecond(milliseconds)?.to_zoned_datetime(shanghai()?);
    Ok((zoned.date(), zoned.strftime("%Y-%m-%dT%H:%M:%S%.3f%:z").to_string()))
}

fn round_hours(hours: f64) -> f64 {
    let rounded = (hours * 100.0).round() / 100.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

#[derive(Debug, Error)]
pub enum EffortError {
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error("date processing failed: {0}")]
    Date(#[from] jiff::Error),
    #[error("month must not be in the future")]
    FutureMonth,
    #[error("month contains no reportable days")]
    EmptyMonth,
    #[error("organizationId is required when the current user has no last-used organization")]
    MissingOrganization,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EffortMonthlyArgs {
    /// Calendar month in YYYY-MM form. Defaults to the current Asia/Shanghai month.
    #[serde(default)]
    pub month: Option<String>,
    /// Central-edition organization ID. Defaults to the current user's last-used organization.
    #[serde(default)]
    pub organization_id: Option<String>,
    /// `concise` returns daily totals; `detailed` also includes records and work item titles.
    #[serde(default)]
    pub format: ResponseFormat,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EffortMonthly {
    pub month: String,
    pub start_date: String,
    pub end_date: String,
    pub timezone: &'static str,
    pub through_today: bool,
    pub format: ResponseFormat,
    pub total_hours: f64,
    pub record_count: usize,
    pub days: Vec<EffortDay>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EffortDay {
    pub date: String,
    pub total_hours: f64,
    pub record_count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub records: Vec<EffortRecordView>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EffortRecordView {
    pub id: String,
    pub workitem_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub hours: f64,
    pub work_type: Option<String>,
    pub description: Option<String>,
    pub gmt_start: String,
    pub gmt_end: String,
    pub gmt_create: String,
    pub gmt_modified: String,
}

impl EffortRecordView {
    fn new(
        record: EffortRecord,
        workitems: &HashMap<String, WorkItemRef>,
    ) -> Result<Self, jiff::Error> {
        let workitem = workitems.get(&record.workitem_id);
        Ok(Self {
            id: record.id,
            workitem_id: record.workitem_id,
            serial_number: workitem.and_then(|item| item.serial_number.clone()),
            subject: workitem.and_then(|item| item.subject.clone()),
            hours: round_hours(record.actual_time),
            work_type: record.work_type,
            description: record.description,
            gmt_start: local_datetime(record.gmt_start)?.1,
            gmt_end: local_datetime(record.gmt_end)?.1,
            gmt_create: local_datetime(record.gmt_create)?.1,
            gmt_modified: local_datetime(record.gmt_modified)?.1,
        })
    }
}

struct WorkItemRef {
    serial_number: Option<String>,
    subject: Option<String>,
}

impl RenderMarkdown for EffortMonthly {
    fn render_markdown(&self) -> Result<String, askama::Error> {
        EffortMonthlyTemplate { report: self, detailed: self.format.is_detailed() }.render()
    }
}

#[derive(Template)]
#[template(path = "effort/monthly.md")]
struct EffortMonthlyTemplate<'a> {
    report: &'a EffortMonthly,
    detailed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_month_stops_at_today_and_zero_fills() {
        let today = Date::new(2026, 12, 7).unwrap();
        let range = MonthRange::new(None, today).unwrap();
        assert_eq!(range.month, "2026-12");
        assert_eq!(range.first.to_string(), "2026-12-01");
        assert_eq!(range.end.to_string(), "2026-12-07");
        assert_eq!(range.next_month.to_string(), "2027-01-01");
        assert_eq!(range.days.len(), 7);
        assert!(range.through_today);
    }

    #[test]
    fn past_month_covers_the_full_month() {
        let today = Date::new(2026, 12, 7).unwrap();
        let range = MonthRange::new(Some("2026-11"), today).unwrap();
        assert_eq!(range.end.to_string(), "2026-11-30");
        assert_eq!(range.next_month.to_string(), "2026-12-01");
        assert_eq!(range.days.len(), 30);
        assert!(!range.through_today);
    }

    #[test]
    fn future_month_is_rejected() {
        let today = Date::new(2026, 12, 7).unwrap();
        assert!(matches!(MonthRange::new(Some("2027-01"), today), Err(EffortError::FutureMonth)));
    }

    #[test]
    fn timestamps_use_shanghai_calendar_dates() {
        let (date, formatted) = local_datetime(1_796_572_800_000).unwrap();
        assert_eq!(date.to_string(), "2026-12-07");
        assert!(formatted.contains("+08:00"));
    }
}
