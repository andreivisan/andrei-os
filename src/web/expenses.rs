//! The expenses page, and uploading spreadsheets to it.

use askama::Template;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::IntoResponse;
use base64::Engine;
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row as _;

use super::AppState;
use super::error::ApiError;
use super::pages::{Layout, PageResult, html, layout};
use crate::expenses::detect::{self, Found, Mapping};
use crate::expenses::report::{self, Report, Row};
use crate::expenses::{Month, exact, table, whole};
use crate::service::expenses::{self as service, CategoryPatch, NewExpense};
use crate::service::invalid;
use crate::time::today;

/// Payments listed at once.
const LIST: i64 = 300;

// ------------------------------------------------------------------ page

/// A column of the chart: one month, split by category.
pub struct Stack {
    pub href: String,
    pub label: String,
    pub year: Option<String>,
    pub title: String,
    pub total: String,
    pub shown: bool,
    /// Height in % of the axis, colour slot (0 = other), name, amount.
    pub parts: Vec<(f64, i64, String, String)>,
}

impl Stack {
    fn height(&self) -> f64 {
        self.parts.iter().map(|p| p.0).sum()
    }
}

pub struct CategoryLine {
    pub id: i64,
    pub name: String,
    pub slot: i64,
    pub amount: String,
    pub kind: String,
    pub budget: Option<String>,
    /// Width of the bar in %: of the budget, or of the biggest category.
    pub width: i64,
    pub over: bool,
    pub note: String,
}

pub struct TableRow {
    pub name: String,
    pub slot: i64,
    /// (amount, strength of the shade in %, link)
    pub cells: Vec<(String, i64, String)>,
    pub average: String,
}

pub struct Payment {
    pub id: i64,
    pub day: String,
    pub description: String,
    pub category: i64,
    pub amount: String,
    pub received: bool,
    pub typed: bool,
}

pub struct ImportLine {
    pub id: i64,
    pub file: String,
    pub when: String,
    pub payments: i64,
}

pub struct View {
    pub r: Report,
    pub previous: Option<Month>,
    pub next: Option<Month>,
    pub months: Vec<Month>,
    pub compared: Option<(String, bool)>,
    pub left: Option<(String, String)>,
    pub ticks: Vec<(f64, String)>,
    pub stacks: Vec<Stack>,
    pub legend: Vec<(i64, String)>,
    pub lines: Vec<CategoryLine>,
    pub table: Vec<TableRow>,
    pub totals: Vec<String>,
    pub average: String,
    pub regular_year: String,
    pub payments: Vec<Payment>,
    pub payments_sum: String,
    pub more: bool,
    pub all: Vec<report::Category>,
    pub q: String,
    pub category: i64,
    pub filtered: bool,
}

impl View {
    fn at(&self, m: &Month) -> String {
        link(&self.r, *m)
    }
    fn whole(&self, cents: &i64) -> String {
        whole(*cents)
    }
    fn exact(&self, cents: &i64) -> String {
        exact(*cents)
    }
}

fn link(r: &Report, m: Month) -> String {
    if r.currencies.len() > 1 {
        format!("/expenses?month={m}&currency={}", r.currency)
    } else {
        format!("/expenses?month={m}")
    }
}

#[derive(Template)]
#[template(path = "expenses.html")]
pub struct ExpensesTpl {
    layout: Layout,
    view: Option<View>,
    imports: Vec<ImportLine>,
    today: String,
}

#[derive(Deserialize)]
pub struct PageQ {
    month: Option<String>,
    currency: Option<String>,
    category: Option<String>,
    q: Option<String>,
}

pub async fn page(State(st): State<AppState>, Query(q): Query<PageQ>) -> PageResult {
    let day = today(st.cfg.tz);
    let month = q.month.as_deref().and_then(Month::parse);
    let report = report::load(&st.pool, q.currency.as_deref(), month, day).await?;
    let view = match report {
        Some(r) => Some(build(&st, r, &q, day).await?),
        None => None,
    };
    let imports = sqlx::query(
        "SELECT i.id, i.file_name, i.imported_at, count(e.id) AS n FROM expense_imports i
           LEFT JOIN expenses e ON e.import_id = i.id GROUP BY i.id ORDER BY i.id DESC",
    )
    .fetch_all(&st.pool)
    .await?
    .iter()
    .map(|r| ImportLine {
        id: r.get("id"),
        file: r.get("file_name"),
        when: when(&st, r.get("imported_at")),
        payments: r.get("n"),
    })
    .collect();
    html(ExpensesTpl {
        layout: layout(&st, "expenses", "Expenses").await?,
        view,
        imports,
        today: day.to_string(),
    })
}

fn when(st: &AppState, at: String) -> String {
    chrono::DateTime::parse_from_rfc3339(&at)
        .map(|t| t.with_timezone(&st.cfg.tz).format("%-d %b %Y").to_string())
        .unwrap_or_default()
}

/// A round number to end the axis on that also halves nicely.
fn ceiling(max: i64) -> i64 {
    let units = (max as f64 / 100.0).max(1.0);
    let step = 10f64.powf(units.log10().floor());
    let top = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0]
        .into_iter()
        .map(|m| m * step)
        .find(|v| *v >= units);
    (top.unwrap_or(units) * 100.0) as i64
}

fn slot(r: &Row) -> i64 {
    r.category.slot.unwrap_or(0)
}

async fn build(st: &AppState, r: Report, q: &PageQ, day: NaiveDate) -> anyhow::Result<View> {
    // ---- chart: categories keep their colour and their place in the stack
    let mut stacked: Vec<&Row> = r.rows.iter().filter(|x| slot(x) > 0).collect();
    stacked.sort_by_key(|x| slot(x));
    let rest: Vec<&Row> = r.rows.iter().filter(|x| slot(x) == 0).collect();
    // refunds can push a category below zero; bars only show what was spent
    let height = |i: usize| -> i64 { r.rows.iter().map(|x| x.months[i].max(0)).sum() };
    let top = ceiling((0..r.window.len()).map(height).max().unwrap_or(0));
    let percent = |v: i64| v as f64 / top as f64 * 100.0;
    let stacks = r
        .window
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let mut parts: Vec<(f64, i64, String, String)> = stacked
                .iter()
                .filter(|x| x.months[i] > 0)
                .map(|x| {
                    (
                        percent(x.months[i]),
                        slot(x),
                        x.category.name.clone(),
                        whole(x.months[i]),
                    )
                })
                .collect();
            let other: i64 = rest.iter().map(|x| x.months[i].max(0)).sum();
            if other > 0 {
                parts.push((percent(other), 0, "Other".into(), whole(other)));
            }
            Stack {
                href: link(&r, *m),
                label: m.short(),
                year: (i == 0 || m.short() == "Jan").then(|| m.to_string()[..4].to_string()),
                title: m.long(),
                total: whole(r.totals[i]),
                shown: *m == r.month,
                parts,
            }
        })
        .collect();
    let mut legend: Vec<(i64, String)> = stacked
        .iter()
        .filter(|x| x.months.iter().any(|v| *v > 0))
        .map(|x| (slot(x), x.category.name.clone()))
        .collect();
    if rest.iter().any(|x| x.months.iter().any(|v| *v > 0)) {
        legend.push((0, "Other".into()));
    }

    // ---- this month by category
    let biggest = r.rows.iter().map(|x| x.now).max().unwrap_or(0).max(1);
    let lines = r
        .rows
        .iter()
        .filter(|x| x.now != 0 || x.category.budget.is_some())
        .map(|x| {
            let budget = x.category.budget;
            let width = x.now.max(0) * 100 / budget.unwrap_or(biggest).max(1);
            let note = match (budget, x.usual) {
                (Some(b), _) if x.now > b => format!("{} over {}", whole(x.now - b), whole(b)),
                (Some(b), _) => format!("{} left of {}", whole(b - x.now), whole(b)),
                (None, Some(0)) => "new".into(),
                (None, Some(u)) => format!("usually {}", whole(u)),
                (None, None) => String::new(),
            };
            CategoryLine {
                id: x.category.id,
                name: x.category.name.clone(),
                slot: slot(x),
                amount: whole(x.now),
                kind: x.category.kind.clone(),
                budget: budget.map(|b| (b as f64 / 100.0).to_string()),
                width: width.clamp(0, 100),
                over: x.over_budget() > 0,
                note,
            }
        })
        .collect();

    // ---- every category by month: the chart's numbers
    let peak = r
        .rows
        .iter()
        .flat_map(|x| x.months.iter())
        .copied()
        .max()
        .unwrap_or(0)
        .max(1);
    let mut by_size: Vec<&Row> = r.rows.iter().collect();
    by_size.sort_by_key(|x| -x.average);
    let table = by_size
        .iter()
        .map(|x| TableRow {
            name: x.category.name.clone(),
            slot: slot(x),
            cells: x
                .months
                .iter()
                .zip(&r.window)
                .map(|(v, m)| {
                    let text = if *v == 0 { String::new() } else { whole(*v) };
                    // the square root keeps small categories visible next to rent
                    let shade = ((v.max(&0).to_owned() as f64 / peak as f64).sqrt() * 32.0) as i64;
                    (
                        text,
                        shade,
                        format!("{}&category={}", link(&r, *m), x.category.id),
                    )
                })
                .collect(),
            average: whole(x.average),
        })
        .collect();

    // ---- payments
    let category = q
        .category
        .as_deref()
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let text =
        q.q.as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
    let like = format!(
        "%{}%",
        text.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let filter = "FROM expenses e JOIN expense_categories c ON c.id = e.category_id
                  WHERE e.currency = ?1 AND e.day >= ?2 AND e.day < ?3 AND (?4 = 0 OR e.category_id = ?4)
                    AND (?5 = '%%' OR e.description LIKE ?5 ESCAPE '\\' OR e.merchant LIKE ?5 ESCAPE '\\' OR c.name LIKE ?5 ESCAPE '\\')";
    // a search looks through the whole year shown, a plain list at one month
    let from = if text.is_empty() {
        r.month
    } else {
        r.window[0].min(r.month)
    };
    let to = if text.is_empty() {
        r.month
    } else {
        r.window[r.window.len() - 1].max(r.month)
    }
    .plus(1);
    let bind = |sql: String| {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(r.currency.clone())
            .bind(from.first_day().to_string())
            .bind(to.first_day().to_string())
            .bind(category)
            .bind(like.clone())
    };
    let sum = bind(format!("SELECT count(*) AS n, COALESCE(sum(CASE WHEN ?4 <> 0 OR c.kind = 'expense' THEN e.amount END), 0) AS sum {filter}")).fetch_one(&st.pool).await?;
    let payments: Vec<Payment> = bind(format!(
        "SELECT e.id, e.day, e.description, e.category_id, e.amount, e.import_id IS NULL AS typed, c.name AS category, c.kind {filter}
          ORDER BY e.day DESC, e.id DESC LIMIT {LIST}"
    ))
    .fetch_all(&st.pool)
    .await?
    .iter()
    .map(|p| {
        let amount: i64 = p.get("amount");
        let description: String = p.get("description");
        let d: NaiveDate = p.get::<String, _>("day").parse().unwrap_or(day);
        Payment {
            id: p.get("id"),
            day: d.format("%-d %b").to_string(),
            description: if description.is_empty() { p.get("category") } else { description },
            category: p.get("category_id"),
            received: amount < 0 || p.get::<String, _>("kind") == "income",
            amount: exact(amount.abs()),
            typed: p.get("typed"),
        }
    })
    .collect();

    let mut all: Vec<report::Category> =
        sqlx::query_as("SELECT id, name, kind, budget, slot FROM expense_categories")
            .fetch_all(&st.pool)
            .await?;
    all.sort_by_key(|c| c.name.to_lowercase());

    let compared = match (r.usual_by_today, r.usual) {
        (Some(u), _) => Some((u, "than usual by this day")),
        (None, Some(u)) => Some((u, "than usual")),
        _ => None,
    }
    .filter(|(u, _)| *u > 0)
    .map(|(u, words)| {
        let d = r.spent - u;
        (
            format!(
                "{} {} {words}",
                whole(d.abs()),
                if d > 0 { "more" } else { "less" }
            ),
            d > 0,
        )
    });
    let left = (r.income > 0).then(|| {
        let left = r.income - r.spent;
        (
            whole(left),
            format!("{}% of what came in", left * 100 / r.income),
        )
    });
    Ok(View {
        previous: (r.month > r.first).then(|| r.month.plus(-1)),
        next: (r.month < r.last).then(|| r.month.plus(1)),
        months: (0..=r.first.until(r.last))
            .rev()
            .map(|n| r.first.plus(n))
            .collect(),
        compared,
        left,
        ticks: [0.0, 0.5, 1.0]
            .map(|f| (100.0 - f * 100.0, whole((top as f64 * f) as i64)))
            .to_vec(),
        stacks,
        legend,
        lines,
        table,
        totals: r.totals.iter().map(|t| whole(*t)).collect(),
        average: whole(r.totals.iter().sum::<i64>() / r.totals.len() as i64),
        regular_year: whole(r.regular.iter().map(|x| x.per_year()).sum()),
        more: sum.get::<i64, _>("n") > LIST,
        payments_sum: whole(sum.get::<i64, _>("sum").abs()),
        payments,
        all,
        filtered: category != 0 || !text.is_empty(),
        q: text,
        category,
        r,
    })
}

/// For the home page: what was spent this month, and how that compares.
pub async fn summary(st: &AppState, day: NaiveDate) -> anyhow::Result<Option<(String, String)>> {
    let latest = report::latest(&st.pool, day).await?;
    Ok(latest.map(|(spent, currency, month)| {
        (
            format!("{} {currency}", whole(spent)),
            month.first_day().format("in %B").to_string(),
        )
    }))
}

const EXAMPLE: &str = "Date,Description,Category,Amount\n\
2026-12-01,Rent December,Home,2400.00\n\
2026-12-02,Kaufland,Groceries,186.40\n\
2026-12-03,Netflix,Subscriptions,55.99\n\
2026-12-05,Metrorex,Transport,80.00\n";

pub async fn example() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"expenses-example.csv\"",
            ),
        ],
        EXAMPLE,
    )
}

// ------------------------------------------------------------------ API

type ApiResult = Result<Json<Value>, ApiError>;

/// The browser keeps the file and sends it again to import it, so nothing of it
/// is stored before that.
#[derive(Deserialize)]
pub struct Upload {
    name: String,
    /// base64
    data: String,
    #[serde(default)]
    mapping: Mapping,
    #[serde(default)]
    replace: bool,
}

async fn found(st: &AppState, u: &mut Upload) -> anyhow::Result<Found> {
    u.name = u
        .name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(120)
        .collect();
    if u.name.is_empty() {
        return Err(invalid("the file has no name"));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(u.data.as_bytes())
        .map_err(|_| invalid("the upload was damaged, try again"))?;
    let (name, mapping) = (u.name.clone(), u.mapping.clone());
    // reading a big workbook takes a moment of pure computing
    let mut f =
        tokio::task::spawn_blocking(move || detect::find(&name, &table::read(&bytes)?, &mapping))
            .await??;
    if f.entries.is_empty() {
        return Err(invalid("no payments found with these columns"));
    }
    if f.entries.iter().any(|e| e.currency.is_empty()) {
        let unit = service::main_currency(&st.pool).await?;
        f.entries
            .iter_mut()
            .filter(|e| e.currency.is_empty())
            .for_each(|e| e.currency = unit.clone());
        f.mapping.unit = Some(unit);
    }
    Ok(f)
}

pub async fn preview(State(st): State<AppState>, Json(mut u): Json<Upload>) -> ApiResult {
    let f = found(&st, &mut u).await?;
    let (known, earlier) = service::compare(&st.pool, &u.name, &f.entries).await?;
    let mut categories: Vec<(String, i64, usize)> = vec![];
    for e in &f.entries {
        let name = if e.category.is_empty() {
            service::UNCATEGORISED
        } else {
            &e.category
        };
        match categories.iter_mut().find(|c| c.0 == name) {
            Some(c) => (c.1, c.2) = (c.1 + e.amount, c.2 + 1),
            None => categories.push((name.to_string(), e.amount, 1)),
        }
    }
    categories.sort_by_key(|c| -c.1.abs());
    let days = || f.entries.iter().map(|e| e.day);
    let day = |d: Option<NaiveDate>| d.map(|d| d.format("%-d %b %Y").to_string());
    // Mostly the same payments: a newer version of that file, not another one
    // that happens to share its name.
    let newer = earlier
        .as_ref()
        .is_some_and(|e| e.payments > 0 && e.shared * 2 >= e.payments);
    Ok(Json(json!({
        "name": u.name, "count": f.entries.len(), "known": known,
        "from": day(days().min()), "to": day(days().max()),
        "categories": categories.iter().take(40).map(|(n, sum, c)| json!({ "name": n, "total": whole(*sum), "count": c })).collect::<Vec<_>>(),
        "category_count": categories.len(),
        "sample": f.entries.iter().take(5).map(|e| json!({
            "day": day(Some(e.day)), "description": e.description, "category": e.category,
            "amount": exact(e.amount), "currency": e.currency })).collect::<Vec<_>>(),
        "sheets": f.sheets, "columns": f.columns, "mapping": f.mapping, "is_list": f.is_list,
        "skipped": f.skipped,
        "earlier": earlier.map(|e| json!({ "when": when(&st, e.imported_at), "payments": e.payments, "shared": e.shared })),
        "newer": newer,
    })))
}

pub async fn import(State(st): State<AppState>, Json(mut u): Json<Upload>) -> ApiResult {
    let f = found(&st, &mut u).await?;
    let newest = f
        .entries
        .iter()
        .map(|e| e.day)
        .max()
        .unwrap_or_default()
        .min(today(st.cfg.tz));
    let saved = service::import(&st.pool, &u.name, &f.entries, u.replace).await?;
    Ok(Json(
        json!({ "saved": saved, "month": Month::of(newest).to_string() }),
    ))
}

pub async fn remove_import(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    service::remove_import(&st.pool, id).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn create(State(st): State<AppState>, Json(e): Json<NewExpense>) -> ApiResult {
    Ok(Json(json!({ "id": service::create(&st.pool, e).await? })))
}

pub async fn delete(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    service::delete(&st.pool, id).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct Recategorise {
    category: String,
    /// Also every other payment to the same merchant.
    #[serde(default)]
    like: bool,
}

pub async fn recategorise(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(c): Json<Recategorise>,
) -> ApiResult {
    let changed = service::recategorise(&st.pool, id, &c.category, c.like).await?;
    let alike: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM expenses o JOIN expenses e ON e.id = ?
          WHERE o.merchant = e.merchant AND e.merchant <> '' AND o.category_id <> e.category_id",
    )
    .bind(id)
    .fetch_one(&st.pool)
    .await?;
    Ok(Json(json!({ "changed": changed, "alike": alike })))
}

pub async fn update_category(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(p): Json<CategoryPatch>,
) -> ApiResult {
    Ok(Json(
        json!({ "id": service::update_category(&st.pool, id, p).await? }),
    ))
}
