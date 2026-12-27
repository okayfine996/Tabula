//! The rows of the shop that the questions are about. They come from fixed rules, so every engine
//! has the same ones and the answers never change.
use std::fmt::Write as _;

use chrono::{Days, NaiveDate, NaiveDateTime, TimeDelta};

use super::super::*;

const CITIES: [&str; 8] = [
    "北京", "上海", "广州", "深圳", "杭州", "成都", "武汉", "西安",
];
const CATEGORIES: [(&str, Option<usize>); 12] = [
    ("电子", None),
    ("服装", None),
    ("食品", None),
    ("手机", Some(1)),
    ("电脑", Some(1)),
    ("配件", Some(1)),
    ("男装", Some(2)),
    ("女装", Some(2)),
    ("零食", Some(3)),
    ("饮料", Some(3)),
    ("手机壳", Some(6)),
    ("充电器", Some(6)),
];
/// The categories that have products.
const LEAVES: [usize; 8] = [4, 5, 7, 8, 9, 10, 11, 12];
const PRODUCTS: usize = 60;
/// The last products were never sold.
const SOLD: usize = 57;
const ORDERS: usize = 2_400;
const METHODS: [&str; 3] = ["alipay", "wechat", "card"];
const BATCH: usize = 200;

/// Rows on their way into a table.
struct Rows {
    table: &'static str,
    rows: Vec<String>,
}

impl Rows {
    fn new(table: &'static str) -> Self {
        let rows = Vec::new();
        Self { table, rows }
    }

    fn add(&mut self, row: String) {
        self.rows.push(row);
    }

    async fn insert(self, driver: &dyn DatabaseDriver) -> Result<()> {
        for rows in self.rows.chunks(BATCH) {
            let mut sql = format!("INSERT INTO {} VALUES ", self.table);
            for (index, row) in rows.iter().enumerate() {
                write!(sql, "{}({row})", if index == 0 { "" } else { ", " })?;
            }
            driver.execute_sql(&sql).await?;
        }
        Ok(())
    }
}

fn cents(amount: usize) -> String {
    format!("{}.{:02}", amount / 100, amount % 100)
}

fn or_null<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(|| "NULL".to_owned(), |value| value.to_string())
}

fn price(product: usize) -> usize {
    1_090 + (product * 37 % 490) * 100
}

fn day(year: i32, month: u32) -> Result<NaiveDate> {
    NaiveDate::from_ymd_opt(year, month, 1).context("not a day")
}

/// Creates the tables of `schema` and fills them.
pub(super) async fn fill(driver: &dyn DatabaseDriver, schema: &str) -> Result<()> {
    for statement in schema.split(";\n").map(str::trim) {
        if !statement.is_empty() {
            let done = driver.execute_sql(statement).await;
            done.with_context(|| statement.to_owned())?;
        }
    }
    let first = day(2024, 1)?;
    let mut customers = Rows::new("customers");
    for id in 1..=120_usize {
        let city = (id % 15 != 0).then(|| format!("'{}'", CITIES[id * 7 % 8]));
        let level = match id {
            _ if id % 10 == 0 => "gold",
            _ if id % 3 == 0 => "silver",
            _ => "normal",
        };
        let tags = [(6, "wholesale"), (4, "newsletter")];
        let tags = tags.iter().filter(|(every, _)| id % every == 0);
        let tags = json!({"tags": tags.map(|(_, tag)| tag).collect::<Vec<_>>()});
        let since = first + Days::new(u64::try_from(id * 5)?);
        customers.add(format!(
            "{id}, '客户{id:03}', 'user{id}@example.com', {}, '{level}', {}, '{tags}', '{since}'",
            or_null(city),
            or_null((id % 4 == 0).then_some(id / 4)),
        ));
    }
    customers.insert(driver).await?;

    let mut categories = Rows::new("categories");
    for (index, (name, parent)) in CATEGORIES.iter().enumerate() {
        categories.add(format!("{}, '{name}', {}", index + 1, or_null(*parent)));
    }
    categories.insert(driver).await?;

    let mut products = Rows::new("products");
    for id in 1..=PRODUCTS {
        let category = LEAVES[(id - 1) % LEAVES.len()];
        let (name, _) = CATEGORIES[category - 1];
        let is_active = usize::from(id % 11 != 0);
        let price = cents(price(id));
        products.add(format!(
            "{id}, '{name}-{id:02}', {category}, {price}, {is_active}"
        ));
    }
    products.insert(driver).await?;
    fill_orders(driver).await?;
    fill_the_rest(driver).await
}

/// Orders with their lines, payments and refunds.
async fn fill_orders(driver: &dyn DatabaseDriver) -> Result<()> {
    let start = day(2025, 1)?.and_time(Default::default());
    // Prices rose in the middle of the year, so the lines differ from the products.
    let raised = day(2025, 7)?.and_time(Default::default());
    let [mut orders, mut items, mut payments, mut refunds] =
        ["orders", "order_items", "payments", "refunds"].map(Rows::new);
    for id in 1..=ORDERS {
        let at: NaiveDateTime = start + TimeDelta::minutes(i64::try_from(215 * id)?);
        let month = usize::try_from(chrono::Datelike::month(&at))?;
        let status = match id % 20 {
            0 => "cancelled",
            1 => "pending",
            2 => "refunded",
            3..=5 => "shipped",
            6..=12 => "completed",
            _ => "paid",
        };
        let mut total = 0;
        for line in 1..=1 + id % 3 {
            let product = 1 + (id * 13 + line * 29 + id / 57) % SOLD;
            let quantity = 1 + (id + line) % 4;
            let now = price(product);
            let paid = if at < raised { now * 9 / 10 } else { now };
            total += quantity * paid;
            items.add(format!(
                "{id}, {line}, {product}, {quantity}, {}",
                cents(paid)
            ));
        }
        let discount = if id % 9 == 0 { 500 } else { 0 };
        total -= discount;
        let shipped = matches!(status, "shipped" | "completed")
            .then(|| at + TimeDelta::days(i64::try_from(id % 5 + 1).unwrap_or_default()));
        orders.add(format!(
            "{id}, '{}', {}, '{status}', {}, '{at}', {}, {}, {}",
            20_250_000 + id,
            1 + month * 4 + (id * 37 + id / 7) % 60,
            1 + id * id % 3 + usize::from(id % 7 == 0),
            or_null(shipped.map(|at| format!("'{at}'"))),
            cents(discount),
            cents(total),
        ));
        if matches!(status, "cancelled" | "pending") {
            continue;
        }
        let parts = if id % 8 == 2 {
            vec![total / 2, total - total / 2]
        } else {
            vec![total]
        };
        for (index, amount) in parts.into_iter().enumerate() {
            let paid = at + TimeDelta::minutes(i64::try_from(10 + index * 60)?);
            payments.add(format!(
                "{}, {id}, '{}', {}, '{paid}'",
                payments.rows.len() + 1,
                METHODS[(id + index) % METHODS.len()],
                cents(amount),
            ));
        }
        if status == "refunded" {
            let amount = if id % 40 == 2 { total } else { total / 2 };
            let back = at + TimeDelta::days(3);
            let number = refunds.rows.len() + 1;
            refunds.add(format!("{number}, {id}, {}, '{back}'", cents(amount)));
        }
    }
    for rows in [orders, items, payments, refunds] {
        rows.insert(driver).await?;
    }
    Ok(())
}

async fn fill_the_rest(driver: &dyn DatabaseDriver) -> Result<()> {
    let mut inventory = Rows::new("inventory");
    // The last two products are not in the list of products.
    for product in 1..=PRODUCTS + 2 {
        for (number, warehouse) in [(1, "北京仓"), (2, "上海仓")] {
            if product <= PRODUCTS || number == 1 {
                let quantity = (product * 17 + number * 23) % 40;
                inventory.add(format!("{product}, '{warehouse}', {quantity}"));
            }
        }
    }
    inventory.insert(driver).await?;

    let mut employees = Rows::new("employees");
    for id in 1..=15_usize {
        let title = match id {
            1 => "总经理",
            2..=4 => "经理",
            _ => "员工",
        };
        let manager = (id > 1).then(|| if id <= 4 { 1 } else { 2 + id % 3 });
        employees.add(format!(
            "{id}, '员工{id:02}', '{title}', {}",
            or_null(manager)
        ));
    }
    employees.insert(driver).await?;

    let mut old = Rows::new("tmp_orders_2024");
    for id in 1..=50_usize {
        let note = (id % 2 == 1).then_some("'导入测试'");
        old.add(format!(
            "{id}, {id}, {}, {}",
            cents(id * 750),
            or_null(note)
        ));
    }
    old.insert(driver).await
}
