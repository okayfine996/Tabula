use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Datelike, Local, NaiveTime, TimeZone, Timelike, Weekday};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum Schedule {
    #[default]
    Manual,
    Minutes(u32),
    Daily {
        time: NaiveTime,
        weekdays: bool,
    },
}

impl Schedule {
    pub fn parse(mode: usize, value: &str) -> Result<Self> {
        match mode {
            0 => Ok(Self::Manual),
            1 => {
                let minutes = value.trim().parse::<u32>().context("请输入间隔分钟数")?;
                ensure!((1..=10080).contains(&minutes), "间隔为 1 到 10,080 分钟");
                Ok(Self::Minutes(minutes))
            }
            _ => Ok(Self::Daily {
                time: NaiveTime::parse_from_str(value.trim(), "%H:%M")
                    .context("时间请用 24 小时制，例如 08:30")?,
                weekdays: mode == 3,
            }),
        }
    }
    pub fn mode(&self) -> usize {
        match self {
            Self::Manual => 0,
            Self::Minutes(_) => 1,
            Self::Daily { weekdays, .. } => {
                if *weekdays {
                    3
                } else {
                    2
                }
            }
        }
    }
    pub fn field(&self) -> String {
        match self {
            Self::Manual => "".into(),
            Self::Minutes(n) => n.to_string(),
            Self::Daily { time, .. } => time.format("%H:%M").to_string(),
        }
    }
    pub fn label(&self) -> String {
        match self {
            Self::Manual => "手动运行".into(),
            Self::Minutes(n) => format!("每 {n} 分钟"),
            Self::Daily { time, weekdays } => format!(
                "{} {}",
                if *weekdays { "工作日" } else { "每天" },
                time.format("%H:%M")
            ),
        }
    }
    // Calculate from the current time on completion. Never replay missed
    // runs after sleep or start another instance while the first is active.
    pub fn next(&self, after: DateTime<Local>) -> Result<Option<DateTime<Local>>> {
        match self {
            Self::Manual => Ok(None),
            Self::Minutes(n) => {
                ensure!((1..=10080).contains(n), "无效的任务间隔");
                Ok(Some(
                    after
                        .checked_add_signed(chrono::Duration::minutes(*n as i64))
                        .context("时间超出范围")?,
                ))
            }
            Self::Daily { time, weekdays } => {
                ensure!(
                    time.second() == 0 && time.nanosecond() == 0,
                    "请指定小时和分钟"
                );
                for i in 0..10 {
                    let date = after
                        .date_naive()
                        .checked_add_days(chrono::Days::new(i))
                        .context("日期超出范围")?;
                    if *weekdays && matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {
                        continue;
                    }
                    // A repeated wall-clock time during DST runs once. A
                    // missing time is skipped rather than silently shifted.
                    if let Some(next) = Local.from_local_datetime(&date.and_time(*time)).earliest()
                        && next > after
                    {
                        return Ok(Some(next));
                    }
                }
                anyhow::bail!("无法计算下次运行时间")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn friday_to_monday_and_interval_from_completion() -> Result<()> {
        let fri = Local
            .with_ymd_and_hms(2026, 12, 18, 12, 0, 0)
            .earliest()
            .unwrap();
        assert_eq!(
            Schedule::parse(3, "12:00")?.next(fri)?.unwrap().weekday(),
            Weekday::Mon
        );
        assert_eq!(
            Schedule::parse(2, "12:01")?.next(fri)?.unwrap().weekday(),
            Weekday::Fri
        );
        assert_eq!(Schedule::parse(1, "7")?.next(fri)?.unwrap().minute(), 7);
        assert!(Schedule::parse(2, "24:70").is_err());
        assert!(Schedule::parse(1, "0").is_err());
        Ok(())
    }
}
