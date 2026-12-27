//! Deterministic fixtures and local, per-column redaction. Transformations
//! produce the same reviewable plans used by table transfer.
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use tokio_util::sync::CancellationToken;

use super::{
    Source,
    changes::{Change, Destination, Plan},
    check_cancel, listed_name, short_value,
    transfer::portable_table,
};
use crate::{
    config::connection::DatabaseKind,
    db::{
        Column, QueryResultSet, quote_identifier,
        schema::{TableColumn, TableSchema},
        value::DbValue,
    },
    i18n::{tf, tr},
    import,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Rule {
    Omit,
    Sequence,
    Next,
    Numbers,
    Decimal,
    Date,
    DateTime,
    Labels,
    Email,
    Phone,
    Word,
    Choice,
    Boolean,
    Uuid,
    Reference,
    Json,
    Company,
    Address,
    City,
    Country,
    CreditCard,
    Iban,
    Ipv4,
    Url,
    Lorem,
    Status,
    Currency,
    Percentage,
    Semver,
    Username,
    ColorHex,
    Keep,
    Cover,
    Edges,
    Alias,
    MaskedEmail,
    NumericNoise,
    DateShift,
    HashToken,
    RegexMask,
    Fixed,
    Null,
}
impl Rule {
    pub fn label(self) -> &'static str {
        match self {
            Self::Omit => tr("使用默认值"),
            Self::Sequence => tr("递增整数"),
            Self::Next => tr("最大值后递增"),
            Self::Numbers => tr("区间整数"),
            Self::Decimal => tr("两位小数"),
            Self::Date => tr("递增日期"),
            Self::DateTime => tr("递增时间"),
            Self::Labels => tr("示例姓名"),
            Self::Email => tr("示例邮箱"),
            Self::Phone => tr("示例号码"),
            Self::Word => tr("前缀 + 编号"),
            Self::Choice => tr("枚举值"),
            Self::Boolean => tr("布尔值"),
            Self::Uuid => "UUID",
            Self::Reference => tr("已有外键"),
            Self::Json => tr("JSON 对象"),
            Self::Company => tr("公司名称"),
            Self::Address => tr("街道地址"),
            Self::City => tr("城市"),
            Self::Country => tr("国家/地区"),
            Self::CreditCard => tr("银行卡号 (Luhn)"),
            Self::Iban => tr("IBAN 账号"),
            Self::Ipv4 => tr("IPv4 地址"),
            Self::Url => tr("示例 URL"),
            Self::Lorem => tr("Lorem 文本"),
            Self::Status => tr("业务状态"),
            Self::Currency => tr("币种代码"),
            Self::Percentage => tr("百分比"),
            Self::Semver => tr("版本号"),
            Self::Username => tr("用户名"),
            Self::ColorHex => tr("十六进制颜色"),
            Self::Keep => tr("保留"),
            Self::Cover => tr("全部遮盖"),
            Self::Edges => tr("保留首尾"),
            Self::Alias => tr("随机代号"),
            Self::MaskedEmail => tr("替换邮箱"),
            Self::NumericNoise => tr("数值扰动 (±%)"),
            Self::DateShift => tr("日期偏移 (±天)"),
            Self::HashToken => tr("SHA-256 摘要脱敏"),
            Self::RegexMask => tr("正则局部遮盖"),
            Self::Fixed => tr("固定值"),
            Self::Null => tr("设为 NULL"),
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            Self::Sequence => tr("起点，默认 1"),
            Self::Numbers | Self::Decimal => tr("最小值..最大值，例如 10..200"),
            Self::Date | Self::DateTime => tr("起始日期 YYYY-MM-DD"),
            Self::Word => tr("文本前缀"),
            Self::Choice => tr("选项之间用 | 分隔"),
            Self::NumericNoise => tr("扰动百分比，例如 10"),
            Self::DateShift => tr("偏移天数，例如 7"),
            Self::RegexMask => tr("正则表达式，匹配部分替换为 ***"),
            Self::Fixed => tr("输入需要写入的值"),
            _ => "",
        }
    }
    pub fn options(mask: bool) -> &'static [Self] {
        if mask {
            &[
                Self::Keep,
                Self::Cover,
                Self::Edges,
                Self::Alias,
                Self::MaskedEmail,
                Self::NumericNoise,
                Self::DateShift,
                Self::HashToken,
                Self::RegexMask,
                Self::Fixed,
                Self::Null,
            ]
        } else {
            &[
                Self::Omit,
                Self::Next,
                Self::Sequence,
                Self::Numbers,
                Self::Decimal,
                Self::Date,
                Self::DateTime,
                Self::Labels,
                Self::Email,
                Self::Phone,
                Self::Username,
                Self::Company,
                Self::Address,
                Self::City,
                Self::Country,
                Self::CreditCard,
                Self::Iban,
                Self::Ipv4,
                Self::Url,
                Self::Lorem,
                Self::Status,
                Self::Currency,
                Self::Percentage,
                Self::Semver,
                Self::ColorHex,
                Self::Word,
                Self::Choice,
                Self::Boolean,
                Self::Uuid,
                Self::Reference,
                Self::Json,
                Self::Fixed,
                Self::Null,
            ]
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Setting {
    pub field: String,
    pub rule: Rule,
    pub arg: String,
}
fn contains(text: &str, names: &[&str]) -> bool {
    names.iter().any(|s| text.contains(s))
}
pub fn defaults(schema: &TableSchema, kind: &DatabaseKind, mask: bool) -> Vec<Setting> {
    schema
        .columns
        .iter()
        .map(|c| {
            let name = c.name.to_ascii_lowercase();
            let ty = c.data_type.to_ascii_lowercase();
            // `NUMBER` without a scale usually holds whole numbers.
            let number = ty.starts_with("number");
            let integer = number && !ty.contains(',')
                || ty.contains("int") && !contains(&ty, &["interval", "point"]);
            let numeric = integer
                || number
                || contains(&ty, &["numeric", "decimal", "real", "float", "double"]);
            let foreign = schema.foreign_keys.iter().any(|k| k.column == c.name);
            let choices = enum_choices(&c.data_type);
            let rule = if mask {
                if c.primary_key || foreign || import::is_non_importable_column(kind, c) {
                    Rule::Keep
                } else if contains(&name, &["email", "e_mail", "邮箱"]) {
                    Rule::MaskedEmail
                } else if contains(
                    &name,
                    &[
                        "phone",
                        "mobile",
                        "电话",
                        "手机",
                        "身份证",
                        "identity",
                        "passport",
                    ],
                ) {
                    if numeric { Rule::Keep } else { Rule::Edges }
                } else if contains(
                    &name,
                    &["secret", "password", "token", "address", "地址", tr("密码")],
                ) {
                    Rule::Cover
                } else if contains(&name, &["name", "姓名", "联系人"]) {
                    Rule::Alias
                } else {
                    Rule::Keep
                }
            } else if import::is_generated_column(kind, c) || c.extra.ends_with("SERIAL") {
                Rule::Omit
            } else if foreign {
                Rule::Reference
            } else if c.primary_key && integer {
                Rule::Next
            } else if c.primary_key || ty == "uuid" {
                Rule::Uuid
            } else if c.default_value.is_some() {
                Rule::Omit
            } else if choices.is_some() {
                Rule::Choice
            } else if ty.contains("bool") || ty == "bit" || ty.starts_with("tinyint(1)") {
                Rule::Boolean
            } else if contains(&ty, &["timestamp", "datetime"]) {
                Rule::DateTime
            } else if ty == "date" {
                Rule::Date
            } else if integer {
                Rule::Numbers
            } else if numeric {
                Rule::Decimal
            } else if ty.contains("json") {
                Rule::Json
            } else if contains(&name, &["email", "邮箱"]) {
                Rule::Email
            } else if contains(&name, &["mobile", "phone", "电话", "手机"]) {
                Rule::Phone
            } else if contains(&name, &["name", "姓名"]) {
                Rule::Labels
            } else if contains(&ty, &["blob", "bytea", "binary", "raw"]) {
                Rule::Omit
            } else {
                Rule::Word
            };
            let arg = match rule {
                Rule::Numbers => "1..100".into(),
                Rule::Decimal => "10..500".into(),
                Rule::Word => format!("{}-", c.name),
                Rule::Choice => choices.unwrap_or_default(),
                Rule::Date | Rule::DateTime => chrono::Local::now().date_naive().to_string(),
                _ => String::new(),
            };
            Setting {
                field: c.name.clone(),
                rule,
                arg,
            }
        })
        .collect()
}

/// The values of a type such as `enum('new','it''s')`, the way [`Rule::Choice`] takes them.
/// `None` for any other type, and for values that the rule cannot hold.
fn enum_choices(data_type: &str) -> Option<String> {
    let head = data_type.get(.."enum(".len())?;
    if !head.eq_ignore_ascii_case("enum(") {
        return None;
    }
    let mut rest = data_type[head.len()..].strip_suffix(')')?;
    let mut values = Vec::new();
    loop {
        rest = rest.strip_prefix('\'')?;
        let mut value = String::new();
        loop {
            let end = rest.find('\'')?;
            value.push_str(&rest[..end]);
            rest = &rest[end + 1..];
            match rest.strip_prefix('\'') {
                Some(after) => {
                    value.push('\'');
                    rest = after;
                }
                None => break,
            }
        }
        if value.is_empty() || value.contains(['|', '\\']) {
            return None;
        }
        values.push(value);
        if rest.is_empty() {
            return Some(values.join("|"));
        }
        rest = rest.strip_prefix(',')?;
    }
}

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
}
fn range(arg: &str, random: &mut Random, scale: i64) -> Result<i64> {
    let (a, b) = if arg.trim().is_empty() {
        ("1", "100")
    } else {
        arg.split_once("..")
            .context(tr("请使用整数区间，例如 1..100"))?
    };
    let min = a
        .trim()
        .parse::<i64>()?
        .checked_mul(scale)
        .context(tr("最小值超出限制"))?;
    let max = b
        .trim()
        .parse::<i64>()?
        .checked_mul(scale)
        .context(tr("最大值超出限制"))?;
    let size = max
        .checked_sub(min)
        .and_then(|d| d.checked_add(1))
        .filter(|n| *n > 0)
        .context(tr("无效的数字区间"))?;
    Ok(min + (random.next() % (size as u64)) as i64)
}

async fn reference_values(db: &Source, table: &TableSchema, name: &str) -> Result<Vec<DbValue>> {
    let fk = table
        .foreign_keys
        .iter()
        .find(|f| f.column == name)
        .context(tr("这个字段没有外键"))?;
    ensure!(
        table
            .foreign_keys
            .iter()
            .filter(|k| k.name == fk.name)
            .count()
            == 1,
        tr("复合外键请手动指定成组的值")
    );
    let mut db = db.clone();
    if db.kind.rules().text.qualified
        && let Some(namespace) = fk.referenced_schema.as_ref().filter(|n| !n.is_empty())
    {
        db.namespace = namespace.clone();
    }
    let field = if fk.referenced_column.is_empty() {
        let target = db.schema(&fk.referenced_table).await?;
        let keys = target
            .columns
            .iter()
            .filter(|c| c.primary_key)
            .collect::<Vec<_>>();
        ensure!(keys.len() == 1, tr("无法确定关联字段"));
        keys[0].name.clone()
    } else {
        fk.referenced_column.clone()
    };
    let column = quote_identifier(&db.kind, &field);
    let from = format!(
        "{} WHERE {column} IS NOT NULL ORDER BY {column}",
        db.object(&fk.referenced_table)
    );
    let result = db.rows(&db.limited(&column, &from, 1000)).await?;
    ensure!(
        !result.rows.is_empty(),
        tf!(
            "引用表 {} 没有可用记录",
            "Referenced table {} has no usable records",
            fk.referenced_table
        )
    );
    Ok(result
        .rows
        .iter()
        .filter_map(|row| row.first().cloned())
        .collect())
}

fn make_value(
    setting: &Setting,
    row: usize,
    reference: &[DbValue],
    rng: &mut Random,
) -> Result<DbValue> {
    let arg = &setting.arg;
    let n = row + 1;
    let v = match setting.rule {
        Rule::Sequence | Rule::Next => {
            let start = if arg.trim().is_empty() {
                1
            } else {
                arg.trim().parse::<i64>()?
            };
            DbValue::Int(start.checked_add(row as i64).context(tr("序列溢出"))?)
        }
        Rule::Numbers => DbValue::Int(range(arg, rng, 1)?),
        Rule::Decimal => {
            let cents = range(arg, rng, 100)?;
            let sign = if cents < 0 { "-" } else { "" };
            DbValue::Text(format!(
                "{sign}{}.{:02}",
                cents.unsigned_abs() / 100,
                cents.unsigned_abs() % 100
            ))
        }
        Rule::Date | Rule::DateTime => {
            let date = if arg.trim().is_empty() {
                chrono::Local::now().date_naive()
            } else {
                chrono::NaiveDate::parse_from_str(arg.trim(), "%Y-%m-%d")?
            };
            if setting.rule == Rule::Date {
                DbValue::DateTime(
                    date.checked_add_days(chrono::Days::new(row as u64))
                        .context(tr("日期超出范围"))?
                        .to_string(),
                )
            } else {
                DbValue::DateTime(
                    date.and_hms_opt(9, 0, 0)
                        .context(tr("无法构造起始时间"))?
                        .checked_add_signed(chrono::Duration::minutes(row as i64 * 15))
                        .context(tr("日期超出范围"))?
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string(),
                )
            }
        }
        Rule::Labels => {
            let family = ["王", "陈", "蓝", "齐", "周", "夏", "张", "于", "林", "许"];
            let given = [
                "语", "岚", "昀", "柏", "若", "乔", "文", "清", "泽", "宁", "海", "云", "煦", "茗",
            ];
            let mut i = |len: usize| (rng.next() % len as u64) as usize;
            DbValue::Text(format!(
                "{}{}{}",
                family[i(family.len())],
                given[i(given.len())],
                given[i(given.len())]
            ))
        }
        Rule::Email => DbValue::Text(format!(
            "sample-{n}-{:04x}@example.invalid",
            rng.next() & 65535
        )),
        Rule::Phone => DbValue::Text(format!("000{n:08}")),
        Rule::Word => DbValue::Text(format!("{arg}{n:04}")),
        Rule::Choice => {
            let choices = arg.split('|').filter(|s| !s.is_empty()).collect::<Vec<_>>();
            ensure!(!choices.is_empty(), tr("请输入枚举值"));
            DbValue::Text(choices[rng.next() as usize % choices.len()].to_owned())
        }
        Rule::Boolean => DbValue::Bool(rng.next() % 2 == 1),
        Rule::Uuid => {
            let mut b = [0_u8; 16];
            b[..8].copy_from_slice(&rng.next().to_be_bytes());
            b[8..].copy_from_slice(&rng.next().to_be_bytes());
            b[6] = (b[6] & 15) | 64;
            b[8] = (b[8] & 63) | 128;
            let h = crate::db::value::hex_bytes(&b);
            DbValue::Text(format!(
                "{}-{}-{}-{}-{}",
                &h[..8],
                &h[8..12],
                &h[12..16],
                &h[16..20],
                &h[20..]
            ))
        }
        Rule::Json => DbValue::Json(serde_json::json!({"sample":true,"number":n}).to_string()),
        Rule::Company => {
            const PREFIX: [&str; 6] = ["星河", "远航", "华章", "北辰", "青松", "云起"];
            const SUFFIX: [&str; 4] = ["科技", "数据", "贸易", "信息"];
            DbValue::Text(format!(
                "{}{}有限公司",
                PREFIX[rng.next() as usize % PREFIX.len()],
                SUFFIX[rng.next() as usize % SUFFIX.len()]
            ))
        }
        Rule::Address => {
            const STREETS: [&str; 5] = ["中山路", "解放大道", "科技园路", "滨海西路", "长安街"];
            DbValue::Text(format!(
                "{} {} 号",
                STREETS[rng.next() as usize % STREETS.len()],
                1 + (rng.next() % 299)
            ))
        }
        Rule::City => {
            const CITIES: [&str; 8] = [
                "北京", "上海", "深圳", "杭州", "成都", "Tokyo", "London", "Berlin",
            ];
            DbValue::Text(CITIES[rng.next() as usize % CITIES.len()].into())
        }
        Rule::Country => {
            const COUNTRIES: [&str; 6] = ["CN", "US", "JP", "DE", "GB", "SG"];
            DbValue::Text(COUNTRIES[rng.next() as usize % COUNTRIES.len()].into())
        }
        Rule::CreditCard => {
            // Generate a valid 16-digit test card number with Luhn check digit (4242 prefix).
            let mut digits = [0u8; 16];
            digits[0] = 4;
            digits[1] = 2;
            digits[2] = 4;
            digits[3] = 2;
            for d in &mut digits[4..15] {
                *d = (rng.next() % 10) as u8;
            }
            let sum: u32 = digits[..15]
                .iter()
                .rev()
                .enumerate()
                .map(|(i, &d)| {
                    let v = u32::from(d);
                    if i % 2 == 0 {
                        let doubled = v * 2;
                        if doubled > 9 { doubled - 9 } else { doubled }
                    } else {
                        v
                    }
                })
                .sum();
            digits[15] = ((10 - (sum % 10)) % 10) as u8;
            DbValue::Text(digits.iter().map(|d| (b'0' + *d) as char).collect())
        }
        Rule::Iban => DbValue::Text(format!(
            "DE{:02}50010517{:010}",
            10 + (rng.next() % 89),
            rng.next() % 10_000_000_000
        )),
        Rule::Ipv4 => {
            let v = rng.next();
            DbValue::Text(format!("192.0.{}.{}", (v >> 8) & 255, 1 + (v & 253)))
        }
        Rule::Url => DbValue::Text(format!("https://example.invalid/items/{n}")),
        Rule::Lorem => {
            const WORDS: [&str; 8] = [
                "lorem",
                "ipsum",
                "dolor",
                "sit",
                "amet",
                "consectetur",
                "adipiscing",
                "elit",
            ];
            let count = 4 + (rng.next() as usize % 5);
            let text = (0..count)
                .map(|_| WORDS[rng.next() as usize % WORDS.len()])
                .collect::<Vec<_>>()
                .join(" ");
            DbValue::Text(text)
        }
        Rule::Status => {
            const STATES: [&str; 5] = ["pending", "active", "processing", "completed", "archived"];
            DbValue::Text(STATES[rng.next() as usize % STATES.len()].into())
        }
        Rule::Currency => {
            const CODES: [&str; 6] = ["CNY", "USD", "EUR", "JPY", "GBP", "HKD"];
            DbValue::Text(CODES[rng.next() as usize % CODES.len()].into())
        }
        Rule::Percentage => DbValue::Float(((rng.next() % 10001) as f64) / 100.0),
        Rule::Semver => DbValue::Text(format!(
            "{}.{}.{}",
            1 + (rng.next() % 5),
            rng.next() % 20,
            rng.next() % 50
        )),
        Rule::Username => DbValue::Text(format!("user_{n}_{:03x}", rng.next() & 0xfff)),
        Rule::ColorHex => DbValue::Text(format!("#{:06X}", rng.next() & 0xFF_FFFF)),
        Rule::Reference => {
            ensure!(!reference.is_empty(), tr("引用表没有可选记录"));
            reference[rng.next() as usize % reference.len()].clone()
        }
        Rule::Fixed => DbValue::Text(arg.clone()),
        Rule::Null => DbValue::Null,
        _ => anyhow::bail!(tr("不适用的生成规则")),
    };
    Ok(v)
}

fn column<'a>(table: &'a TableSchema, name: &str) -> Result<&'a TableColumn> {
    table
        .columns
        .iter()
        .find(|f| f.name == name)
        .with_context(|| {
            tf!(
                "字段 {name} 不存在，请刷新表结构",
                "Column {name} does not exist. Refresh the table structure"
            )
        })
}
fn validate(kind: &DatabaseKind, field: &TableColumn, v: DbValue, row: usize) -> Result<DbValue> {
    ensure!(
        field.nullable || !matches!(v, DbValue::Null),
        tf!("{} 不能为空", "{} must not be null", field.name)
    );
    import::checked_value(kind, field, &v, row + 1)
}
fn rows_for_export(names: Vec<String>, rows: Vec<Vec<DbValue>>) -> QueryResultSet {
    QueryResultSet {
        columns: names.into_iter().map(|name| Column { name }).collect(),
        rows: Arc::new(rows),
        affected_rows: 0,
    }
}

pub async fn generate(
    dest: Destination,
    name: &str,
    mut settings: Vec<Setting>,
    count: usize,
    seed: u64,
    cancel: &CancellationToken,
) -> Result<Plan> {
    ensure!(
        (1..=10_000).contains(&count),
        tr("一次可生成 1 至 10,000 行")
    );
    let db = dest.db.clone();
    let table = db.schema(name).await?;
    settings.retain(|s| s.rule != Rule::Omit);
    ensure!(!settings.is_empty(), tr("请至少选择一个需要生成的字段"));
    let names = settings.iter().map(|s| s.field.clone()).collect::<Vec<_>>();
    let mut references = BTreeMap::new();
    for (i, setting) in settings.iter_mut().enumerate() {
        check_cancel(cancel)?;
        let field = column(&table, &setting.field)?;
        ensure!(
            !import::is_non_importable_column(&db.kind, field),
            tf!(
                "字段 {} 由数据库生成",
                "The database generates column {}",
                field.name
            )
        );
        if setting.rule == Rule::Next {
            let sql = format!(
                "SELECT MAX({}) FROM {}",
                quote_identifier(&db.kind, &field.name),
                db.object(&table.name)
            );
            let result = db.rows(&sql).await?;
            let last = result
                .rows
                .first()
                .and_then(|row| row.first())
                .filter(|v| !matches!(v, DbValue::Null))
                .map(|v| v.display().parse::<i64>())
                .transpose()
                .context(tr("最大值不是有效整数"))?
                .unwrap_or_default();
            setting.arg = last.checked_add(1).context(tr("序列超出范围"))?.to_string();
        } else if setting.rule == Rule::Reference {
            references.insert(i, reference_values(&db, &table, &field.name).await?);
        }
    }
    let mut rng = Random(seed);
    let mut plan = Plan::new(dest, table, None);
    let mut data = Vec::with_capacity(count);
    for row in 0..count {
        check_cancel(cancel)?;
        let mut values = Vec::with_capacity(settings.len());
        for (i, setting) in settings.iter().enumerate() {
            let fk = references.get(&i).map(Vec::as_slice).unwrap_or_default();
            let value = make_value(setting, row, fk, &mut rng)
                .with_context(|| tf!("字段 {}", "Column {}", setting.field))?;
            let field = column(&plan.table, &setting.field)?;
            values.push(validate(&db.kind, field, value, row)?);
        }
        plan.insert(&names, &values)?;
        if plan.differences.len() < 200 {
            plan.differences.push(Change {
                action: "新增",
                key: tf!("第 {} 行", "Row {}", row + 1),
                before: String::new(),
                after: names
                    .iter()
                    .zip(&values)
                    .map(|(c, v)| format!("{c}={}", short_value(v)))
                    .collect::<Vec<_>>()
                    .join(" · "),
            });
        }
        data.push(values);
    }
    plan.data = Some(rows_for_export(names, data));
    Ok(plan)
}

fn masked_value(
    rule: &Setting,
    v: &DbValue,
    aliases: &mut HashMap<(String, String), String>,
) -> Result<DbValue> {
    if matches!(v, DbValue::Null) {
        return Ok(DbValue::Null);
    }
    Ok(match rule.rule {
        Rule::Keep => v.clone(),
        Rule::Null => DbValue::Null,
        Rule::Cover => DbValue::Text("***".into()),
        Rule::Fixed => DbValue::Text(rule.arg.clone()),
        Rule::Edges => {
            let s = v.display();
            let mut chars = s.chars();
            DbValue::Text(match (chars.next(), chars.next_back()) {
                (Some(first), Some(last)) if !chars.as_str().is_empty() => {
                    format!("{first}***{last}")
                }
                _ => "***".into(),
            })
        }
        Rule::Alias | Rule::MaskedEmail => {
            let key = (rule.field.clone(), v.display());
            if !aliases.contains_key(&key) {
                let mut bytes = [0u8; 10];
                getrandom::fill(&mut bytes).context(tr("生成随机代号失败"))?;
                let code = crate::db::value::hex_bytes(&bytes);
                aliases.insert(key.clone(), code);
            }
            let alias = &aliases[&key];
            DbValue::Text(if rule.rule == Rule::MaskedEmail {
                format!("{alias}@example.invalid")
            } else {
                format!("id_{alias}")
            })
        }
        Rule::NumericNoise => {
            let pct = if rule.arg.trim().is_empty() {
                10.0
            } else {
                rule.arg
                    .trim()
                    .parse::<f64>()
                    .context(tr("扰动百分比必须是数字"))?
                    .clamp(0.0, 100.0)
            };
            let base = match v {
                DbValue::Int(n) => *n as f64,
                DbValue::Float(f) => *f,
                _ => v.display().trim().parse::<f64>().unwrap_or(0.0),
            };
            let mut bytes = [0u8; 8];
            getrandom::fill(&mut bytes).context(tr("生成随机扰动失败"))?;
            let unit = (u64::from_le_bytes(bytes) as f64 / u64::MAX as f64) * 2.0 - 1.0;
            let adjusted = base * (1.0 + unit * (pct / 100.0));
            match v {
                DbValue::Int(_) => DbValue::Int(adjusted.round() as i64),
                _ => DbValue::Float((adjusted * 100.0).round() / 100.0),
            }
        }
        Rule::DateShift => {
            let days = if rule.arg.trim().is_empty() {
                7i64
            } else {
                rule.arg
                    .trim()
                    .parse::<i64>()
                    .context(tr("日期偏移必须是整数"))?
                    .clamp(-3650, 3650)
            };
            let text = v.display();
            if let Ok(date) = chrono::NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d") {
                let shifted = date
                    .checked_add_signed(chrono::Duration::days(days))
                    .context(tr("日期偏移溢出"))?;
                DbValue::DateTime(shifted.to_string())
            } else {
                DbValue::Text(text)
            }
        }
        Rule::HashToken => {
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(format!("{}:{}", rule.field, v.display()).as_bytes());
            DbValue::Text(format!(
                "tok_{}",
                &crate::db::value::hex_bytes(&digest)[..16]
            ))
        }
        Rule::RegexMask => {
            let pat = rule.arg.trim();
            ensure!(
                !pat.is_empty() && pat.len() <= 256,
                tr("请输入 1..=256 字节的正则表达式")
            );
            let re = regex::RegexBuilder::new(pat)
                .size_limit(1 << 20)
                .dfa_size_limit(1 << 20)
                .build()
                .context(tr("正则表达式无效"))?;
            DbValue::Text(re.replace_all(&v.display(), "***").into_owned())
        }
        _ => anyhow::bail!(tr("不适用的脱敏规则")),
    })
}

pub async fn mask(
    dest: Destination,
    name: &str,
    settings: Vec<Setting>,
    new_name: Option<String>,
    cancel: &CancellationToken,
) -> Result<Plan> {
    let db = dest.db.clone();
    let schema = db.schema(name).await?;
    let (target, create) = if let Some(new) = new_name {
        let new = listed_name(&db.kind, &new);
        ensure!(
            new != name && !db.driver.list_tables(&db.namespace).await?.contains(&new),
            tr("请使用尚未存在的新表名")
        );
        let (table, ddl) = portable_table(&db, &new, &schema, true)?;
        (table, Some(ddl))
    } else {
        ensure!(
            schema.columns.iter().any(|c| c.primary_key),
            tr("原表没有主键，请使用创建副本")
        );
        (schema.clone(), None)
    };
    let settings = settings
        .into_iter()
        .filter(|s| s.rule != Rule::Keep)
        .collect::<Vec<_>>();
    ensure!(!settings.is_empty(), tr("请选择至少一个需要脱敏的字段"));
    let sample = db.sample(name, 50_000).await?;
    check_cancel(cancel)?;
    ensure!(
        !sample.partial(),
        tr("超过 50,000 行，已停止，未写入数据库")
    );
    let names = sample
        .set
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect::<Vec<_>>();
    let mut changes = vec![];
    for setting in settings {
        let field = column(&schema, &setting.field)?;
        ensure!(
            !field.primary_key,
            tf!(
                "不支持修改主键 {}",
                "Primary key {} cannot be changed",
                field.name
            )
        );
        if create.is_none() {
            ensure!(
                !schema.foreign_keys.iter().any(|fk| fk.column == field.name),
                tf!(
                    "请在副本中处理外键 {}",
                    "Handle foreign key {} in the copy",
                    field.name
                )
            );
            ensure!(
                !import::is_non_importable_column(&db.kind, field),
                tf!(
                    "无法修改生成列 {}",
                    "Generated column {} cannot be changed",
                    field.name
                )
            );
        }
        let index = names
            .iter()
            .position(|c| c == &field.name)
            .context(tr("字段不在查询结果中"))?;
        changes.push((index, setting));
    }
    let mut aliases = HashMap::new();
    let mut data = Vec::with_capacity(sample.len);
    let mut plan = Plan::new(dest, target, create);
    for (row, original) in sample.rows().iter().enumerate() {
        check_cancel(cancel)?;
        let mut values = original.clone();
        for (i, setting) in &changes {
            let v = masked_value(setting, &original[*i], &mut aliases)?;
            values[*i] = validate(&db.kind, column(&plan.table, &setting.field)?, v, row)?;
        }
        if plan.create.is_some() {
            plan.insert(&names, &values)?;
        } else if values != *original {
            plan.update(&names, original, &values)?;
        } else {
            plan.unchanged += 1;
            data.push(values);
            continue;
        }
        if plan.differences.len() < 200 {
            plan.differences.push(Change {
                action: if plan.create.is_some() {
                    "新增"
                } else {
                    "更新"
                },
                key: tf!("第 {} 行", "Row {}", row + 1),
                before: String::new(),
                after: changes
                    .iter()
                    .map(|(i, s)| format!("{}={}", s.field, short_value(&values[*i])))
                    .collect::<Vec<_>>()
                    .join(" · "),
            });
        }
        data.push(values);
    }
    plan.data = Some(rows_for_export(names, data));
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn dest() -> Result<Destination> {
        Ok(Destination {
            db: crate::studio::demo().await?,
            label: "Shop".into(),
            read_only: false,
        })
    }
    #[tokio::test]
    async fn seeded_orders_use_existing_keys_and_round_trip() -> Result<()> {
        let target = dest().await?;
        let schema = target.db.schema("orders").await?;
        let settings = defaults(&schema, &target.db.kind, false);
        let token = CancellationToken::new();
        let plan = generate(target.clone(), "orders", settings.clone(), 7, 2026, &token).await?;
        let same = generate(target.clone(), "orders", settings, 7, 2026, &token).await?;
        assert_eq!(plan.sql(10), same.sql(10));
        assert_eq!(plan.inserts, 7);
        assert_eq!(target.db.driver.count_rows("orders", None).await?, 425);
        plan.apply().await?;
        assert_eq!(target.db.driver.count_rows("orders", None).await?, 432);
        Ok(())
    }
    #[tokio::test]
    async fn masking_copy_preserves_source_nulls_and_equal_values() -> Result<()> {
        let target = dest().await?;
        let db = &target.db;
        db.driver
            .execute_sql(
                "CREATE TABLE private_info(id INTEGER PRIMARY KEY,name TEXT,email TEXT); INSERT \
                 INTO private_info VALUES(1,'Anna','a@example.org'),(2,'Anna',NULL);",
            )
            .await?;
        let settings = defaults(&db.schema("private_info").await?, &db.kind, true);
        let token = CancellationToken::new();
        let plan = mask(
            target.clone(),
            "private_info",
            settings.clone(),
            Some("public_copy".into()),
            &token,
        )
        .await?;
        assert!(!plan.sql(4).contains("Anna") && !plan.sql(4).contains("a@example.org"));
        plan.apply().await?;
        let rows = db.rows("SELECT * FROM public_copy ORDER BY id").await?;
        assert_eq!(rows.rows[0][1], rows.rows[1][1]);
        assert_eq!(rows.rows[1][2], DbValue::Null);
        assert_eq!(
            db.rows("SELECT name FROM private_info WHERE id=1")
                .await?
                .rows[0][0]
                .display(),
            "Anna"
        );
        let update = mask(target.clone(), "private_info", settings, None, &token).await?;
        update.apply().await?;
        assert_ne!(
            db.rows("SELECT name FROM private_info WHERE id=1")
                .await?
                .rows[0][0]
                .display(),
            "Anna"
        );
        Ok(())
    }

    #[test]
    fn test_should_read_the_values_of_an_enum_type() {
        assert_eq!(
            enum_choices("enum('new','it''s','a,b')").as_deref(),
            Some("new|it's|a,b")
        );
        assert_eq!(enum_choices("ENUM('小')").as_deref(), Some("小"));
        for other in [
            "",
            "varchar(9)",
            "enum()",
            "enum('a|b')",
            "enum('')",
            "enum('a'",
            "Enum8('a' = 1)",
            "枚举类型",
        ] {
            assert_eq!(enum_choices(other), None, "{other}");
        }
    }

    #[test]
    fn test_should_generate_luhn_card_and_apply_new_mask_rules() -> Result<()> {
        let mut rng = Random(42);
        let card = make_value(
            &Setting {
                field: "card".into(),
                rule: Rule::CreditCard,
                arg: String::new(),
            },
            0,
            &[],
            &mut rng,
        )?
        .display();
        assert_eq!(card.len(), 16);
        let luhn_sum: u32 = card
            .bytes()
            .rev()
            .enumerate()
            .map(|(i, b)| {
                let v = u32::from(b - b'0');
                if i % 2 == 1 {
                    let d = v * 2;
                    if d > 9 { d - 9 } else { d }
                } else {
                    v
                }
            })
            .sum();
        assert_eq!(luhn_sum % 10, 0);

        let mut aliases = HashMap::new();
        let h1 = masked_value(
            &Setting {
                field: "email".into(),
                rule: Rule::HashToken,
                arg: String::new(),
            },
            &DbValue::Text("alice@example.org".into()),
            &mut aliases,
        )?;
        let h2 = masked_value(
            &Setting {
                field: "email".into(),
                rule: Rule::HashToken,
                arg: String::new(),
            },
            &DbValue::Text("alice@example.org".into()),
            &mut aliases,
        )?;
        assert_eq!(h1, h2);
        assert!(h1.display().starts_with("tok_"));

        let shifted = masked_value(
            &Setting {
                field: "dt".into(),
                rule: Rule::DateShift,
                arg: "5".into(),
            },
            &DbValue::DateTime("2026-01-10".into()),
            &mut aliases,
        )?;
        assert_eq!(shifted.display(), "2026-01-15");

        let rx = masked_value(
            &Setting {
                field: "note".into(),
                rule: Rule::RegexMask,
                arg: r"\d{4}".into(),
            },
            &DbValue::Text("code-1234-ok".into()),
            &mut aliases,
        )?;
        assert_eq!(rx.display(), "code-***-ok");
        Ok(())
    }
}
