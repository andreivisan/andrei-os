//! One month of spending, put next to the months before it. Plain arithmetic:
//! every number can be checked against the payments.

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, NaiveDate};
use sqlx::{FromRow, SqlitePool};

use super::{Month, exact, whole};

/// Months shown side by side.
pub const WINDOW: i32 = 12;
/// "Usual" is the average of up to this many months before.
const USUAL: i32 = 6;

#[derive(Debug, Clone, FromRow)]
pub struct Category {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub budget: Option<i64>,
    pub slot: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub category: Category,
    /// One per month of the window.
    pub months: Vec<i64>,
    pub now: i64,
    /// Average of the months before; None in the first month.
    pub usual: Option<i64>,
    pub average: i64,
}

impl Row {
    pub fn over_budget(&self) -> i64 {
        self.category.budget.map_or(0, |b| (self.now - b).max(0))
    }
}

/// Something worth a look.
#[derive(Debug, Clone, PartialEq)]
pub struct Tip {
    pub icon: &'static str,
    pub title: String,
    pub detail: String,
    /// What it is about: a category id or a merchant, to open its payments.
    pub category: Option<i64>,
    pub search: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Regular {
    pub name: String,
    pub search: String,
    pub amount: i64,
    pub yearly: bool,
    /// The price before it went up.
    pub was: Option<i64>,
    pub last: NaiveDate,
}

impl Regular {
    pub fn per_year(&self) -> i64 {
        if self.yearly {
            self.amount
        } else {
            self.amount * 12
        }
    }
}

#[derive(Debug)]
pub struct Report {
    pub currency: String,
    pub currencies: Vec<String>,
    pub month: Month,
    pub first: Month,
    pub last: Month,
    pub window: Vec<Month>,
    /// Spending categories, biggest of the month first.
    pub rows: Vec<Row>,
    /// Spent per month of the window.
    pub totals: Vec<i64>,
    pub spent: i64,
    pub income: i64,
    pub usual: Option<i64>,
    /// The month is still running: usual spending up to the same day.
    pub usual_by_today: Option<i64>,
    pub tips: Vec<Tip>,
    /// What going back to the usual level would keep.
    pub above_usual: i64,
    pub above_count: usize,
    pub regular: Vec<Regular>,
}

struct Paid {
    merchant: String,
    description: String,
    day: NaiveDate,
    amount: i64,
}

/// Spent in the newest month that has begun, in the main currency: what `load`
/// would say, without looking at every payment.
pub async fn latest(
    pool: &SqlitePool,
    today: NaiveDate,
) -> anyhow::Result<Option<(i64, String, Month)>> {
    let currency: Option<String> = sqlx::query_scalar(
        "SELECT currency FROM expenses GROUP BY currency ORDER BY count(*) DESC, currency LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    let Some(currency) = currency else {
        return Ok(None);
    };
    let (first, last): (String, String) =
        sqlx::query_as("SELECT min(day), max(day) FROM expenses WHERE currency = ?")
            .bind(&currency)
            .fetch_one(pool)
            .await?;
    let month = |d: &str| d.get(..7).and_then(Month::parse);
    let (Some(first), Some(last)) = (month(&first), month(&last)) else {
        return Ok(None);
    };
    let m = last.min(Month::of(today).max(first));
    let spent: Option<i64> = sqlx::query_scalar(
        "SELECT sum(amount) FROM expenses JOIN expense_categories c ON c.id = category_id
          WHERE currency = ? AND day >= ? AND day < ? AND c.kind = 'expense'",
    )
    .bind(&currency)
    .bind(m.first_day().to_string())
    .bind(m.plus(1).first_day().to_string())
    .fetch_one(pool)
    .await?;
    Ok(Some((spent.unwrap_or(0), currency, m)))
}

/// None while there are no expenses at all.
pub async fn load(
    pool: &SqlitePool,
    currency: Option<&str>,
    month: Option<Month>,
    today: NaiveDate,
) -> anyhow::Result<Option<Report>> {
    let currencies: Vec<String> = sqlx::query_scalar(
        "SELECT currency FROM expenses GROUP BY currency ORDER BY count(*) DESC, currency",
    )
    .fetch_all(pool)
    .await?;
    let Some(currency) = currency
        .filter(|c| currencies.iter().any(|x| x == c))
        .or(currencies.first().map(String::as_str))
    else {
        return Ok(None);
    };
    let categories: Vec<Category> =
        sqlx::query_as("SELECT id, name, kind, budget, slot FROM expense_categories")
            .fetch_all(pool)
            .await?;
    let sums: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT substr(day, 1, 7), category_id, sum(amount) FROM expenses WHERE currency = ? GROUP BY 1, 2",
    )
    .bind(currency)
    .fetch_all(pool)
    .await?;
    let mut by: HashMap<(Month, i64), i64> = HashMap::new();
    for (m, c, sum) in &sums {
        if let Some(m) = Month::parse(m) {
            by.insert((m, *c), *sum);
        }
    }
    let this_month = Month::of(today);
    let (Some(first), Some(last)) = (by.keys().map(|k| k.0).min(), by.keys().map(|k| k.0).max())
    else {
        return Ok(None);
    };
    // Open on the newest month that has begun; a list may hold future rent.
    let month = month
        .unwrap_or(last.min(this_month.max(first)))
        .clamp(first, last);
    let end = if month.until(last) < WINDOW {
        last
    } else {
        month
    };
    let start = end.plus(1 - WINDOW).max(first);
    let window: Vec<Month> = (0..=start.until(end)).map(|n| start.plus(n)).collect();
    let before: Vec<Month> = (1..=USUAL)
        .map(|n| month.plus(-n))
        .filter(|m| *m >= first)
        .collect();
    let usual_of = |f: &dyn Fn(Month) -> i64| {
        (!before.is_empty())
            .then(|| before.iter().map(|m| f(*m)).sum::<i64>() / before.len() as i64)
    };
    let at = |m: Month, c: i64| by.get(&(m, c)).copied().unwrap_or(0);

    let mut rows: Vec<Row> = categories
        .iter()
        .filter(|c| c.kind == "expense")
        .map(|c| {
            let months: Vec<i64> = window.iter().map(|m| at(*m, c.id)).collect();
            Row {
                now: at(month, c.id),
                usual: usual_of(&|m| at(m, c.id)),
                average: months.iter().sum::<i64>() / months.len() as i64,
                months,
                category: c.clone(),
            }
        })
        .filter(|r| r.months.iter().any(|v| *v != 0) || r.category.budget.is_some())
        .collect();
    rows.sort_by_key(|r| (-r.now, -r.average, r.category.name.clone()));
    let spent_in = |m: Month| {
        categories
            .iter()
            .filter(|c| c.kind == "expense")
            .map(|c| at(m, c.id))
            .sum::<i64>()
    };
    // Income is written as a positive number in some files and a negative one in others.
    let income = categories
        .iter()
        .filter(|c| c.kind == "income")
        .map(|c| at(month, c.id))
        .sum::<i64>()
        .abs();

    let usual_by_today = if month == this_month && !before.is_empty() {
        let sum: Option<i64> = sqlx::query_scalar(
            "SELECT sum(amount) FROM expenses JOIN expense_categories c ON c.id = category_id
              WHERE currency = ? AND c.kind = 'expense' AND day >= ? AND day < ? AND CAST(substr(day, 9, 2) AS INTEGER) <= ?",
        )
        .bind(currency)
        .bind(before[before.len() - 1].first_day().to_string())
        .bind(month.first_day().to_string())
        .bind(today.day())
        .fetch_one(pool)
        .await?;
        Some(sum.unwrap_or(0) / before.len() as i64)
    } else {
        None
    };

    let paid: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT merchant, description, day, amount FROM expenses JOIN expense_categories c ON c.id = category_id
          WHERE currency = ? AND c.kind = 'expense' AND merchant <> '' AND amount > 0 AND day >= ? AND day < ? ORDER BY day, expenses.id",
    )
    .bind(currency)
    .bind(month.plus(-26).first_day().to_string())
    .bind(month.plus(1).first_day().to_string())
    .fetch_all(pool)
    .await?;
    let mut merchants: BTreeMap<String, Vec<Paid>> = BTreeMap::new();
    for (merchant, description, day, amount) in paid {
        let Ok(day) = day.parse() else { continue };
        merchants.entry(merchant.clone()).or_default().push(Paid {
            merchant,
            description,
            day,
            amount,
        });
    }
    let until =
        (month.plus(1).first_day() - chrono::Duration::days(1)).min(today.max(month.first_day()));
    let mut regular: Vec<Regular> = merchants
        .values()
        .filter_map(|p| regular_payment(p, until))
        .collect();
    regular.sort_by_key(|r| -r.per_year());

    let spent = spent_in(month);
    let mut out = Report {
        currency: currency.to_string(),
        month,
        first,
        last,
        totals: window.iter().map(|m| spent_in(*m)).collect(),
        spent,
        income,
        usual: usual_of(&spent_in),
        usual_by_today,
        tips: vec![],
        above_usual: 0,
        above_count: 0,
        regular,
        rows,
        window,
        currencies: currencies.clone(),
    };
    tips(&mut out, &merchants);
    Ok(Some(out))
}

#[derive(Debug, Default, serde::Serialize)]
pub struct Matches {
    pub currency: String,
    pub payments: usize,
    pub total: f64,
    pub per_month: BTreeMap<String, f64>,
    /// The newest ones: day, what for, category, amount.
    pub newest: Vec<(String, String, String, f64)>,
}

/// Payments by text and category, summed up per currency. Money received
/// counts as negative.
pub async fn search(
    pool: &SqlitePool,
    text: &str,
    category: &str,
    from: NaiveDate,
    to: NaiveDate,
) -> anyhow::Result<Vec<Matches>> {
    let rows: Vec<(String, String, String, String, i64)> = sqlx::query_as(
        "SELECT e.currency, e.day, e.description, c.name, CASE c.kind WHEN 'income' THEN -abs(e.amount) ELSE e.amount END
           FROM expenses e JOIN expense_categories c ON c.id = e.category_id
          WHERE e.day BETWEEN ?1 AND ?2 AND (c.kind <> 'ignore' OR ?4 <> '')
            AND (?3 = '' OR instr(lower(e.description), lower(?3)) OR instr(lower(c.name), lower(?3)))
            AND (?4 = '' OR c.id = (SELECT category_id FROM expense_category_names WHERE key = ?4))
          ORDER BY e.day DESC, e.id DESC",
    )
    .bind(from.to_string())
    .bind(to.to_string())
    .bind(text)
    .bind(crate::text::match_key(category))
    .fetch_all(pool)
    .await?;
    let units = |c: i64| c as f64 / 100.0;
    let mut found: Vec<(i64, BTreeMap<String, i64>, Matches)> = vec![];
    for (currency, day, what, category, amount) in rows {
        let i = found
            .iter()
            .position(|(.., m)| m.currency == currency)
            .unwrap_or_else(|| {
                let m = Matches {
                    currency,
                    ..Default::default()
                };
                found.push((0, BTreeMap::new(), m));
                found.len() - 1
            });
        let (total, months, m) = &mut found[i];
        *total += amount;
        *months.entry(day[..7].to_string()).or_default() += amount;
        m.payments += 1;
        if m.newest.len() < 25 {
            m.newest.push((day, what, category, units(amount)));
        }
    }
    Ok(found
        .into_iter()
        .map(|(total, months, m)| Matches {
            total: units(total),
            per_month: months.into_iter().map(|(k, c)| (k, units(c))).collect(),
            ..m
        })
        .collect())
}

/// One payment a month (or a year), of about the same size, and still running.
fn regular_payment(p: &[Paid], until: NaiveDate) -> Option<Regular> {
    let last = p.last()?;
    let gaps: Vec<i64> = p
        .windows(2)
        .map(|w| (w[1].day - w[0].day).num_days())
        .collect();
    let mut amounts: Vec<i64> = p.iter().map(|x| x.amount).collect();
    amounts.sort_unstable();
    let middle = amounts[amounts.len() / 2];
    let steady = amounts
        .iter()
        .filter(|a| (**a - middle).abs() * 2 <= middle)
        .count()
        * 5
        >= amounts.len() * 4;
    let mostly = |low: i64, high: i64| {
        gaps.iter().filter(|g| (low..=high).contains(*g)).count() * 5 >= gaps.len() * 4
    };
    let since = (until - last.day).num_days();
    let monthly = gaps.len() >= 2 && mostly(24, 38) && since <= 40;
    let yearly = !gaps.is_empty() && mostly(350, 380) && since <= 380;
    if !steady || !(monthly || yearly) {
        return None;
    }
    // a price that goes in steps, not a bill that differs every month
    let mut prices = amounts;
    prices.dedup();
    let was = p.iter().rev().map(|x| x.amount).find(|a| *a != last.amount);
    Some(Regular {
        name: title(&last.merchant),
        search: last.merchant.clone(),
        amount: last.amount,
        yearly,
        was: was.filter(|w| prices.len() <= 3 && last.amount * 100 > w * 102),
        last: last.day,
    })
}

fn title(merchant: &str) -> String {
    merchant
        .split(' ')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn tips(r: &mut Report, merchants: &BTreeMap<String, Vec<Paid>>) {
    let unit = r.currency.clone();
    let scale = r.usual.unwrap_or(r.spent).max(1);
    let mut out: Vec<(i64, Tip)> = vec![];
    for row in &r.rows {
        let name = &row.category.name;
        let more = row.usual.map_or(0, |u| row.now - u);
        // a quarter above the average, and enough money to matter
        let unusual = row.usual.is_some_and(|u| u > 0 && row.now * 4 > u * 5) && more * 50 > scale;
        if unusual {
            r.above_usual += more;
            r.above_count += 1;
        }
        let over = row.over_budget();
        let tip = |icon, title, detail| Tip {
            icon,
            title,
            detail,
            category: Some(row.category.id),
            search: None,
        };
        if over > 0 {
            let budget = whole(row.category.budget.unwrap_or(0));
            out.push((
                over,
                tip(
                    "budget",
                    format!("{name} is {} {unit} over budget", whole(over)),
                    format!("{} spent of {budget} {unit}.", whole(row.now)),
                ),
            ));
        } else if unusual {
            let usual = whole(row.usual.unwrap_or(0));
            out.push((
                more,
                tip(
                    "up",
                    format!("{name}: {} {unit} more than usual", whole(more)),
                    format!("{} this month, {usual} on average before.", whole(row.now)),
                ),
            ));
        }
    }
    let by_merchant = |m: &str| (None, Some(m.to_string()));
    let mut fees = (0, 0, String::new());
    for (merchant, all) in merchants {
        let now: Vec<&Paid> = all.iter().filter(|p| Month::of(p.day) == r.month).collect();
        let sum: i64 = now.iter().map(|p| p.amount).sum();
        let (category, search) = by_merchant(merchant);
        // a habit: many small payments that add up
        if now.len() >= 6 && sum * 33 > scale && sum / now.len() as i64 * 25 < scale {
            out.push((
                sum / 2,
                Tip {
                    icon: "repeat",
                    title: format!(
                        "{}: {} payments, {} {unit}",
                        title(merchant),
                        now.len(),
                        whole(sum)
                    ),
                    detail: format!("Half as often would keep about {} a month.", whole(sum / 2)),
                    category,
                    search: search.clone(),
                },
            ));
        }
        // the same amount twice within a day
        if now.len() <= 4
            && let Some(w) = now.windows(2).find(|w| {
                w[0].amount == w[1].amount
                    && (w[1].day - w[0].day).num_days() <= 1
                    && w[0].amount * 100 > scale
            })
        {
            out.push((
                w[0].amount,
                Tip {
                    icon: "twice",
                    title: format!("{} may have charged twice", title(merchant)),
                    detail: format!(
                        "{} {unit} on {} and again on {}.",
                        exact(w[0].amount),
                        w[0].day.format("%-d %b"),
                        w[1].day.format("%-d %b")
                    ),
                    category,
                    search,
                },
            ));
        }
        for p in now.iter().filter(|p| is_fee(&p.description)) {
            fees = (fees.0 + p.amount, fees.1 + 1, merchant.clone());
        }
    }
    if fees.0 > 0 {
        let n = fees.1;
        out.push((
            fees.0,
            Tip {
                icon: "fee",
                title: format!("{} {unit} in bank fees and interest", exact(fees.0)),
                detail: format!(
                    "{n} {} this month.",
                    if n == 1 { "payment" } else { "payments" }
                ),
                category: None,
                search: (n == 1).then_some(fees.2),
            },
        ));
    }
    for p in &r.regular {
        if let Some(was) = p.was {
            let more = (p.amount - was) * if p.yearly { 1 } else { 12 };
            out.push((
                more / 12,
                Tip {
                    icon: "up",
                    title: format!(
                        "{} went from {} to {} {unit}",
                        p.name,
                        exact(was),
                        exact(p.amount)
                    ),
                    detail: format!("That is {} more a year.", whole(more)),
                    category: None,
                    search: Some(p.search.clone()),
                },
            ));
        }
    }
    out.sort_by_key(|(worth, _)| -worth);
    r.tips = out.into_iter().map(|(_, t)| t).take(8).collect();
}

fn is_fee(description: &str) -> bool {
    const WORDS: &[&str] = &[
        "fee",
        "fees",
        "comision",
        "comisioane",
        "commission",
        "dobanda",
        "interest",
        "penalty",
        "penalitate",
        "penalitati",
        "overdraft",
        "gebuhr",
        "gebuhren",
        "zinsen",
    ];
    crate::text::slugify(description)
        .split('-')
        .any(|w| WORDS.contains(&w))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expenses::{detect, table};
    use crate::service::expenses as service;

    fn day(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    /// Eight months of rent, a subscription whose price goes up, groceries that
    /// jump in August, a coffee habit, a double charge, a fee, and a salary.
    async fn pool() -> SqlitePool {
        let p = crate::db::open_memory().await.unwrap();
        let mut csv = String::from("Date,Description,Amount,Category\n");
        for m in 1..=8 {
            let film = if m < 6 { "40" } else { "55" };
            let food = if m == 8 { 1500 } else { 1000 };
            csv += &format!(
                "2026-{m:02}-01,Rent,2000,Home\n2026-{m:02}-12,Netflix.com,{film},Fun\n2026-{m:02}-20,Kaufland,{food},Food\n2026-{m:02}-25,ACME,9000,Salary\n"
            );
        }
        for d in 1..=10 {
            csv += &format!("2026-08-{d:02},Cafe Central,20,Eating out\n");
        }
        csv += "2026-08-03,Shoe Shop,300,Clothes\n2026-08-04,Shoe Shop,300,Clothes\n2026-08-31,Comision administrare,15,Bank\n";
        let wish = detect::Mapping {
            unit: Some("RON".into()),
            ..Default::default()
        };
        let found = detect::find("x.csv", &table::read(csv.as_bytes()).unwrap(), &wish).unwrap();
        service::import(&p, "x.csv", &found.entries, false)
            .await
            .unwrap();
        p
    }

    #[tokio::test]
    async fn a_month_next_to_the_ones_before() {
        let p = pool().await;
        let r = load(&p, None, None, day("2026-09-10"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.month, Month::new(2026, 8));
        assert_eq!((r.spent, r.income), (437000, 900000));
        assert_eq!(r.window.len(), 8);
        assert_eq!(r.rows[0].category.name, "Home");
        assert_eq!(r.rows[1].usual, Some(100000));
        assert_eq!(*r.totals.last().unwrap(), r.spent);
        // the columns of the table add up to the totals
        for (i, t) in r.totals.iter().enumerate() {
            assert_eq!(r.rows.iter().map(|x| x.months[i]).sum::<i64>(), *t);
        }
        let titles: Vec<&str> = r.tips.iter().map(|t| t.title.as_str()).collect();
        for want in [
            "Food: 500 RON more than usual",
            "Shoe Shop may have charged twice",
            "15.00 RON in bank fees and interest",
            "Cafe Central: 10 payments, 200 RON",
        ] {
            assert!(titles.contains(&want), "{want} not in {titles:?}");
        }
        let names: Vec<(&str, Option<i64>)> =
            r.regular.iter().map(|x| (x.name.as_str(), x.was)).collect();
        assert_eq!(
            names,
            [
                ("Rent", None),
                ("Kaufland", Some(100000)),
                ("Netflix", Some(4000))
            ]
        );
        assert!(
            load(
                &crate::db::open_memory().await.unwrap(),
                None,
                None,
                day("2026-09-10")
            )
            .await
            .unwrap()
            .is_none()
        );
    }

    #[tokio::test]
    async fn payments_are_found_and_summed() {
        let p = pool().await;
        let all = |text: &'static str, category: &'static str| {
            let p = p.clone();
            async move {
                search(&p, text, category, day("2026-07-01"), day("2026-08-31"))
                    .await
                    .unwrap()
            }
        };
        let m = &all("KAUFLAND", "").await[0];
        assert_eq!(
            (m.payments, m.total, m.per_month["2026-08"]),
            (2, 2500.0, 1500.0)
        );
        assert_eq!(all("", "eating OUT").await[0].total, 200.0);
        assert_eq!(all("ACME", "").await[0].total, -18000.0); // income, though the file has it without a minus
        assert!(all("", "no such thing").await.is_empty());
    }

    #[tokio::test]
    async fn a_running_month_is_compared_up_to_the_same_day() {
        let p = pool().await;
        let r = load(&p, None, Some(Month::new(2026, 8)), day("2026-08-12"))
            .await
            .unwrap()
            .unwrap();
        // rent and Netflix are paid by the 12th, groceries are not
        assert_eq!(
            r.usual_by_today,
            Some(200000 + (40 * 3 + 55 * 2 + 40) * 100 / 6)
        );
        // out of range months land on the nearest one
        let r = load(
            &p,
            Some("XXX"),
            Some(Month::new(2030, 1)),
            day("2026-08-12"),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!((r.month, r.currency.as_str()), (Month::new(2026, 8), "RON"));
    }
}
