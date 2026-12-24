use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Datelike, Local, NaiveTime, TimeZone, Timelike, Weekday};
use serde::{Deserialize, Serialize};

use crate::i18n::{tf, tr};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum Schedule {
    #[default]
    Manual,
    Minutes(u32),
    Daily {
        time: NaiveTime,
        weekdays: bool,
    },
    Cron {
        expr: String,
    },
}

fn parse_cron_field(field: &str, min: u32, max: u32) -> Result<Vec<u32>> {
    let mut values = Vec::new();
    for part in field.split(',') {
        let part = part.trim();
        ensure!(!part.is_empty(), tr("Cron 字段不能为空"));
        let (range_part, step) = if let Some((r, s)) = part.split_once('/') {
            let step = s.parse::<u32>().context(tr("Cron 步长必须是正整数"))?;
            ensure!(step >= 1, tr("Cron 步长必须 >= 1"));
            (r, step)
        } else {
            (part, 1)
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let a = a.parse::<u32>().context(tr("Cron 范围起始无效"))?;
            let b = b.parse::<u32>().context(tr("Cron 范围结束无效"))?;
            ensure!(
                a >= min && b <= max && a <= b,
                tf!(
                    "Cron 范围越界 ({min}..={max})",
                    "A cron range is out of bounds ({min}..={max})"
                )
            );
            (a, b)
        } else {
            let v = range_part.parse::<u32>().context(tr("Cron 数值无效"))?;
            ensure!(
                v >= min && v <= max,
                tf!(
                    "Cron 数值越界 ({min}..={max})",
                    "A cron number is out of bounds ({min}..={max})"
                )
            );
            (v, if part.contains('/') { max } else { v })
        };
        let mut cur = start;
        while cur <= end {
            if !values.contains(&cur) {
                values.push(cur);
            }
            match cur.checked_add(step) {
                Some(next) => cur = next,
                None => break,
            }
        }
    }
    values.sort_unstable();
    Ok(values)
}

struct CronFields {
    mins: Vec<u32>,
    hours: Vec<u32>,
    doms: Vec<u32>,
    months: Vec<u32>,
    dows: Vec<u32>,
}

fn parse_cron(expr: &str) -> Result<CronFields> {
    let trimmed = expr.trim();
    ensure!(trimmed.len() <= 128, tr("Cron 表达式过长"));
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    ensure!(
        parts.len() == 5,
        tr("Cron 表达式需要 5 个字段（分 时 日 月 周）")
    );
    Ok(CronFields {
        mins: parse_cron_field(parts[0], 0, 59)?,
        hours: parse_cron_field(parts[1], 0, 23)?,
        doms: parse_cron_field(parts[2], 1, 31)?,
        months: parse_cron_field(parts[3], 1, 12)?,
        dows: parse_cron_field(parts[4], 0, 7)?
            .into_iter()
            .map(|d| if d == 7 { 0 } else { d })
            .collect(),
    })
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

impl Schedule {
    pub fn parse(mode: usize, value: &str) -> Result<Self> {
        match mode {
            0 => Ok(Self::Manual),
            1 => {
                let minutes = value
                    .trim()
                    .parse::<u32>()
                    .context(tr("请输入间隔分钟数"))?;
                ensure!(
                    (1..=10080).contains(&minutes),
                    tr("间隔为 1 到 10,080 分钟")
                );
                Ok(Self::Minutes(minutes))
            }
            4 => {
                let expr = value.trim().to_owned();
                parse_cron(&expr)?;
                Ok(Self::Cron { expr })
            }
            _ => Ok(Self::Daily {
                time: NaiveTime::parse_from_str(value.trim(), "%H:%M")
                    .context(tr("时间请用 24 小时制，例如 08:30"))?,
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
            Self::Cron { .. } => 4,
        }
    }
    pub fn field(&self) -> String {
        match self {
            Self::Manual => "".into(),
            Self::Minutes(n) => n.to_string(),
            Self::Daily { time, .. } => time.format("%H:%M").to_string(),
            Self::Cron { expr } => expr.clone(),
        }
    }
    pub fn label(&self) -> String {
        match self {
            Self::Manual => tr("手动运行").into(),
            Self::Minutes(n) => tf!("每 {n} 分钟", "Every {n} minutes"),
            Self::Daily { time, weekdays } => format!(
                "{} {}",
                if *weekdays {
                    tr("工作日")
                } else {
                    tr("每天")
                },
                time.format("%H:%M")
            ),
            Self::Cron { expr } => format!("Cron ({expr})"),
        }
    }
    pub fn to_cron_expr(&self) -> Option<String> {
        match self {
            Self::Manual => None,
            Self::Minutes(n) if *n < 60 => Some(format!("*/{n} * * * *")),
            Self::Minutes(n) => {
                let hours = (n / 60).max(1);
                Some(format!("0 */{hours} * * *"))
            }
            Self::Daily { time, weekdays } => {
                let dow = if *weekdays { "1-5" } else { "*" };
                Some(format!("{} {} * * {dow}", time.minute(), time.hour()))
            }
            Self::Cron { expr } => Some(expr.clone()),
        }
    }
    pub fn export_crontab(&self, job_name: &str, executable: &str) -> Option<String> {
        let cron = self.to_cron_expr()?;
        let safe_job = job_name.replace(['\'', '\n', '\r'], "");
        Some(format!("{cron} \"{executable}\" run-job '{safe_job}'\n"))
    }
    pub fn export_launchd_plist(&self, job_name: &str, executable: &str) -> Option<String> {
        let label = format!(
            "com.tabula.job.{}",
            job_name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                })
                .collect::<String>()
        );
        let interval = match self {
            Self::Manual => return None,
            Self::Minutes(n) => format!(
                "  <key>StartInterval</key>\n  <integer>{}</integer>\n",
                u64::from(*n) * 60
            ),
            Self::Daily { time, .. } => format!(
                "  <key>StartCalendarInterval</key>\n  \
                 <dict><key>Hour</key><integer>{}</integer><key>Minute</key><integer>{}</\
                 integer></dict>\n",
                time.hour(),
                time.minute()
            ),
            Self::Cron { expr } => format!(
                "  <!-- Cron schedule: {} -->\n  <key>StartInterval</key>\n  \
                 <integer>3600</integer>\n",
                escape_xml(expr)
            ),
        };
        Some(format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>run-job</string>
    <string>{}</string>
  </array>
{interval}</dict>
</plist>
"#,
            escape_xml(&label),
            escape_xml(executable),
            escape_xml(job_name)
        ))
    }
    // Calculate from the current time on completion. Never replay missed
    // runs after sleep or start another instance while the first is active.
    pub fn next(&self, after: DateTime<Local>) -> Result<Option<DateTime<Local>>> {
        match self {
            Self::Manual => Ok(None),
            Self::Minutes(n) => {
                ensure!((1..=10080).contains(n), tr("无效的任务间隔"));
                Ok(Some(
                    after
                        .checked_add_signed(chrono::Duration::minutes(*n as i64))
                        .context(tr("时间超出范围"))?,
                ))
            }
            Self::Daily { time, weekdays } => {
                ensure!(
                    time.second() == 0 && time.nanosecond() == 0,
                    tr("请指定小时和分钟")
                );
                for i in 0..10 {
                    let date = after
                        .date_naive()
                        .checked_add_days(chrono::Days::new(i))
                        .context(tr("日期超出范围"))?;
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
                anyhow::bail!(tr("无法计算下次运行时间"))
            }
            Self::Cron { expr } => {
                let fields = parse_cron(expr)?;
                let mut cur = after
                    .checked_add_signed(chrono::Duration::minutes(1))
                    .context(tr("时间超出范围"))?
                    .with_second(0)
                    .and_then(|d| d.with_nanosecond(0))
                    .context(tr("无法对齐分钟"))?;
                // Bounded lookahead (1 year of minutes) prevents runaway loops.
                for _ in 0..527_040 {
                    let dow = cur.weekday().num_days_from_sunday();
                    if fields.months.contains(&cur.month())
                        && fields.doms.contains(&cur.day())
                        && fields.dows.contains(&dow)
                        && fields.hours.contains(&cur.hour())
                        && fields.mins.contains(&cur.minute())
                    {
                        return Ok(Some(cur));
                    }
                    cur = cur
                        .checked_add_signed(chrono::Duration::minutes(1))
                        .context(tr("时间超出范围"))?;
                }
                anyhow::bail!(tr("一年内没有匹配的 Cron 运行时间"))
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

    #[test]
    fn test_should_parse_cron_and_export_os_schedulers() -> Result<()> {
        let base = Local
            .with_ymd_and_hms(2026, 12, 18, 12, 0, 0)
            .earliest()
            .unwrap();
        let sched = Schedule::parse(4, "*/15 9-17 * * 1-5")?;
        let next = sched.next(base)?.unwrap();
        assert_eq!(next.minute(), 15);
        assert_eq!(next.hour(), 12);
        let crontab = sched
            .export_crontab("nightly-backup", "/usr/local/bin/tabula")
            .unwrap();
        assert!(crontab.starts_with("*/15 9-17 * * 1-5 "));
        let plist = sched
            .export_launchd_plist("nightly-backup", "/usr/local/bin/tabula")
            .unwrap();
        assert!(plist.contains("<string>run-job</string>"));
        assert!(Schedule::parse(4, "61 * * * *").is_err());
        assert!(Schedule::parse(4, "* * *").is_err());
        Ok(())
    }
}
