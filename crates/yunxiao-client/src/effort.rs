use serde::{Deserialize, Deserializer};

use crate::{ApiContext, ClientError, YunxiaoClient, projex_path};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffortRecord {
    pub id: String,
    pub actual_time: f64,
    pub workitem_id: String,
    pub work_type: Option<String>,
    pub description: Option<String>,
    #[serde(deserialize_with = "milliseconds")]
    pub gmt_start: i64,
    #[serde(deserialize_with = "milliseconds")]
    pub gmt_end: i64,
    #[serde(deserialize_with = "milliseconds")]
    pub gmt_create: i64,
    #[serde(deserialize_with = "milliseconds")]
    pub gmt_modified: i64,
}

impl YunxiaoClient {
    pub async fn list_current_user_effort_records(
        &self,
        context: &ApiContext,
        organization_id: Option<&str>,
        start_date: &str,
        end_date: &str,
    ) -> Result<Vec<EffortRecord>, ClientError> {
        let path = projex_path(
            context,
            organization_id,
            &format!("/effortRecords?startDate={start_date}&endDate={end_date}"),
        )?;
        self.get(context, &path).await.map(|(records, _)| records)
    }
}

fn milliseconds<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Milliseconds {
        Number(i64),
        String(String),
    }

    match Milliseconds::deserialize(deserializer)? {
        Milliseconds::Number(value) => Ok(value),
        Milliseconds::String(value) => value.parse().map_err(serde::de::Error::custom),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_accept_numbers_and_strings() {
        let numeric: EffortRecord = serde_json::from_str(
            r#"{"id":"record","actualTime":1.5,"workitemId":"task","gmtStart":1,"gmtEnd":2,"gmtCreate":3,"gmtModified":4}"#,
        )
        .unwrap();
        let strings: EffortRecord = serde_json::from_str(
            r#"{"id":"record","actualTime":1.5,"workitemId":"task","gmtStart":"1","gmtEnd":"2","gmtCreate":"3","gmtModified":"4"}"#,
        )
        .unwrap();
        assert_eq!(numeric.gmt_start, 1);
        assert_eq!(strings.gmt_modified, 4);
    }
}
