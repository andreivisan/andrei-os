//! Changes to the expenses: imports, corrections, categories and budgets.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use sqlx::{SqliteConnection, SqlitePool};

use super::{double_option, invalid, missing};
use crate::expenses::detect::Entry;
use crate::expenses::merchant_key;
use crate::text::{hash_hex, match_key};
use crate::time::now_iso;

pub const UNCATEGORISED: &str = "Uncategorised";
/// Colours for charts. More categories than this share "Other".
pub const SLOTS: i64 = 7;
pub const DEFAULT_CURRENCY: &str = "RON";

/// Recognises a payment when it turns up again in another file. Equal payments
/// of one day are told apart by counting them. A total is recognised by its
/// category and date alone, so a corrected amount replaces the old one.
fn keys(entries: &[Entry]) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    entries
        .iter()
        .map(|e| {
            let day = e.day.to_string();
            let text = match_key(&e.description);
            let base = if e.is_total {
                hash_hex(&["total", &day, &e.currency, &match_key(&e.category)])
            } else {
                let what = if text.is_empty() {
                    match_key(&e.category)
                } else {
                    text
                };
                hash_hex(&["paid", &day, &e.currency, &e.amount.to_string(), &what])
            };
            let n = seen.entry(base.clone()).or_default();
            *n += 1;
            format!("{base}-{n}")
        })
        .collect()
}

#[derive(Debug, Serialize)]
pub struct Earlier {
    pub imported_at: String,
    /// Payments that came from it, and how many of them this file has too.
    pub payments: usize,
    pub shared: usize,
}

/// What importing `entries` would meet: payments already here, and an earlier
/// import of a file with the same name.
pub async fn compare(
    pool: &SqlitePool,
    file: &str,
    entries: &[Entry],
) -> anyhow::Result<(usize, Option<Earlier>)> {
    let new: HashSet<String> = keys(entries).into_iter().collect();
    let known: Vec<String> = sqlx::query_scalar("SELECT key FROM expenses")
        .fetch_all(pool)
        .await?;
    let known = known.iter().filter(|k| new.contains(*k)).count();
    let last: Option<String> =
        sqlx::query_scalar("SELECT max(imported_at) FROM expense_imports WHERE file_name = ?")
            .bind(file)
            .fetch_one(pool)
            .await?;
    let Some(imported_at) = last else {
        return Ok((known, None));
    };
    let before: Vec<String> = sqlx::query_scalar(
        "SELECT key FROM expenses e JOIN expense_imports i ON i.id = e.import_id WHERE i.file_name = ?",
    )
    .bind(file)
    .fetch_all(pool)
    .await?;
    let shared = before.iter().filter(|k| new.contains(*k)).count();
    Ok((
        known,
        Some(Earlier {
            imported_at,
            payments: before.len(),
            shared,
        }),
    ))
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Saved {
    pub added: usize,
    pub changed: usize,
    pub removed: u64,
}

/// Save an import. Payments that are already here are not added again. With
/// `replace`, the file is a newer version of the one with the same name: what
/// is no longer in it goes away.
pub async fn import(
    pool: &SqlitePool,
    file: &str,
    entries: &[Entry],
    replace: bool,
) -> anyhow::Result<Saved> {
    if entries.is_empty() {
        return Err(invalid("there is nothing to import"));
    }
    let mut out = Saved::default();
    let mut tx = crate::db::write(pool).await?;
    let import: i64 =
        sqlx::query_scalar("INSERT INTO expense_imports (file_name) VALUES (?) RETURNING id")
            .bind(file)
            .fetch_one(&mut *tx)
            .await?;
    let keys = keys(entries);
    let mut categories: HashMap<&str, i64> = HashMap::new();
    for (e, key) in entries.iter().zip(&keys) {
        let merchant = merchant_key(&e.description);
        let category = match categories.get(e.category.as_str()) {
            Some(id) if !e.category.is_empty() => *id,
            _ => {
                let id = if e.category.is_empty() {
                    usual_category(&mut tx, &merchant).await?
                } else {
                    category(&mut tx, &e.category).await?
                };
                categories.insert(&e.category, id);
                id
            }
        };
        let old: Option<(i64, i64, i64, bool)> =
            sqlx::query_as("SELECT id, amount, category_id, by_hand FROM expenses WHERE key = ?")
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        match old {
            None => {
                sqlx::query(
                    "INSERT INTO expenses (import_id, key, day, amount, currency, description, merchant, category_id)
                     VALUES (?,?,?,?,?,?,?,?)",
                )
                .bind(import)
                .bind(key)
                .bind(e.day.to_string())
                .bind(e.amount)
                .bind(&e.currency)
                .bind(&e.description)
                .bind(&merchant)
                .bind(category)
                .execute(&mut *tx)
                .await?;
                out.added += 1;
            }
            Some((id, amount, was, by_hand)) => {
                // the file decides, except where the category was chosen here
                let category = if by_hand || e.category.is_empty() {
                    was
                } else {
                    category
                };
                if (amount, was) != (e.amount, category) {
                    sqlx::query("UPDATE expenses SET amount = ?, category_id = ? WHERE id = ?")
                        .bind(e.amount)
                        .bind(category)
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                    out.changed += 1;
                }
            }
        }
    }
    if replace {
        let new: HashSet<&String> = keys.iter().collect();
        let before: Vec<(i64, String)> = sqlx::query_as(
            "SELECT e.id, e.key FROM expenses e JOIN expense_imports i ON i.id = e.import_id
              WHERE i.file_name = ? AND i.id <> ?",
        )
        .bind(file)
        .bind(import)
        .fetch_all(&mut *tx)
        .await?;
        for (id, key) in before {
            let sql = if new.contains(&key) {
                "UPDATE expenses SET import_id = ?1 WHERE id = ?2"
            } else {
                out.removed += 1;
                "DELETE FROM expenses WHERE id = ?2 AND ?1 = ?1"
            };
            sqlx::query(sql)
                .bind(import)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("DELETE FROM expense_imports WHERE file_name = ? AND id <> ?")
            .bind(file)
            .bind(import)
            .execute(&mut *tx)
            .await?;
    }
    // a file that brought nothing new needs no entry in the list
    sqlx::query("DELETE FROM expense_imports WHERE id NOT IN (SELECT import_id FROM expenses WHERE import_id IS NOT NULL)")
        .execute(&mut *tx)
        .await?;
    settle(&mut tx).await?;
    tx.commit().await?;
    Ok(out)
}

/// Remove an import with the payments it brought.
pub async fn remove_import(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    let mut tx = crate::db::write(pool).await?;
    let n = sqlx::query("DELETE FROM expense_imports WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(missing("import"));
    }
    settle(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Forget categories nothing uses, and give the biggest ones without a chart
/// colour the colours that are free. A category keeps its colour for good.
async fn settle(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM expense_categories WHERE budget IS NULL AND id NOT IN (SELECT category_id FROM expenses)")
        .execute(&mut *conn)
        .await?;
    sqlx::query("UPDATE expense_categories SET slot = NULL WHERE kind <> 'expense'")
        .execute(&mut *conn)
        .await?;
    let used: Vec<i64> =
        sqlx::query_scalar("SELECT slot FROM expense_categories WHERE slot IS NOT NULL")
            .fetch_all(&mut *conn)
            .await?;
    let waiting: Vec<i64> = sqlx::query_scalar(
        "SELECT c.id FROM expense_categories c JOIN expenses e ON e.category_id = c.id
          WHERE c.kind = 'expense' AND c.slot IS NULL GROUP BY c.id ORDER BY sum(e.amount) DESC",
    )
    .fetch_all(&mut *conn)
    .await?;
    for (slot, id) in (1..=SLOTS).filter(|s| !used.contains(s)).zip(waiting) {
        sqlx::query("UPDATE expense_categories SET slot = ? WHERE id = ?")
            .bind(slot)
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

// ------------------------------------------------------------------ categories

/// Income and moves between own accounts are not spending. Judged by the name;
/// it can be changed in the app.
fn kind_of(name: &str) -> &'static str {
    const INCOME: &[&str] = &[
        "income",
        "salary",
        "wage",
        "wages",
        "paycheck",
        "salariu",
        "salarii",
        "venit",
        "venituri",
        "gehalt",
        "lohn",
        "einkommen",
        "dividends",
        "dividende",
    ];
    const IGNORE: &[&str] = &["transfer", "transfers", "transferuri", "umbuchung"];
    let slug = crate::text::slugify(name);
    let any = |words: &[&str]| slug.split('-').any(|w| words.contains(&w));
    if any(INCOME) {
        "income"
    } else if any(IGNORE) {
        "ignore"
    } else {
        "expense"
    }
}

/// The category with this name, made if there is none.
async fn category(conn: &mut SqliteConnection, name: &str) -> anyhow::Result<i64> {
    let name = name.trim();
    let key = match match_key(name) {
        k if k.is_empty() => name.to_lowercase(), // an emoji, say
        k => k,
    };
    if key.is_empty() {
        return Err(invalid("a category needs a name"));
    }
    let found: Option<i64> =
        sqlx::query_scalar("SELECT category_id FROM expense_category_names WHERE key = ?")
            .bind(&key)
            .fetch_optional(&mut *conn)
            .await?;
    if let Some(id) = found {
        return Ok(id);
    }
    let id: i64 =
        sqlx::query_scalar("INSERT INTO expense_categories (name, kind) VALUES (?,?) RETURNING id")
            .bind(name)
            .bind(kind_of(name))
            .fetch_one(&mut *conn)
            .await?;
    sqlx::query("INSERT INTO expense_category_names (key, category_id) VALUES (?,?)")
        .bind(key)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(id)
}

/// For a payment without a category: where this merchant's last one went. Typed
/// in, "Kaufland" is also the bank's "Kaufland Bucuresti".
async fn usual_category(conn: &mut SqliteConnection, merchant: &str) -> anyhow::Result<i64> {
    if !merchant.is_empty() {
        let last: Option<i64> = sqlx::query_scalar(
            "SELECT category_id FROM expenses JOIN expense_categories c ON c.id = category_id
              WHERE (merchant = ?1 OR merchant LIKE ?1 || ' %') AND c.name <> ?2
              ORDER BY merchant = ?1 DESC, day DESC LIMIT 1",
        )
        .bind(merchant)
        .bind(UNCATEGORISED)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(id) = last {
            return Ok(id);
        }
    }
    category(conn, UNCATEGORISED).await
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct CategoryPatch {
    pub name: Option<String>,
    pub kind: Option<String>,
    /// Per month, in whole units.
    #[serde(with = "double_option")]
    pub budget: Option<Option<f64>>,
}

fn cents(v: f64) -> anyhow::Result<i64> {
    if v.is_finite() && v.abs() < 1e12 {
        Ok((v * 100.0).round() as i64)
    } else {
        Err(invalid("invalid amount"))
    }
}

/// Returns the category's id: another one when the new name already existed and
/// the two were merged.
pub async fn update_category(pool: &SqlitePool, id: i64, p: CategoryPatch) -> anyhow::Result<i64> {
    let mut tx = crate::db::write(pool).await?;
    let known: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM expense_categories WHERE id = ?)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if !known {
        return Err(missing("category"));
    }
    if let Some(kind) = &p.kind {
        if !["expense", "income", "ignore"].contains(&kind.as_str()) {
            return Err(invalid("invalid kind"));
        }
        sqlx::query("UPDATE expense_categories SET kind = ? WHERE id = ?")
            .bind(kind)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(budget) = p.budget {
        let budget = budget.filter(|b| *b != 0.0).map(cents).transpose()?;
        if budget.is_some_and(|b| b < 0) {
            return Err(invalid("a budget cannot be negative"));
        }
        sqlx::query("UPDATE expense_categories SET budget = ? WHERE id = ?")
            .bind(budget)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let mut now = id;
    if let Some(name) = p.name.as_deref().map(str::trim) {
        now = category(&mut tx, name).await?;
        if now == id {
            sqlx::query("UPDATE expense_categories SET name = ? WHERE id = ?")
                .bind(name)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        } else {
            let used: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM expenses WHERE category_id = ?)")
                    .bind(now)
                    .fetch_one(&mut *tx)
                    .await?;
            // a brand-new name is a rename: keep the row, its colour and budget
            let (from, to) = if used { (id, now) } else { (now, id) };
            for sql in [
                "UPDATE expenses SET category_id = ?1 WHERE category_id = ?2",
                "UPDATE expense_category_names SET category_id = ?1 WHERE category_id = ?2",
                "DELETE FROM expense_categories WHERE id = ?2 AND ?1 <> ?2",
            ] {
                sqlx::query(sql)
                    .bind(to)
                    .bind(from)
                    .execute(&mut *tx)
                    .await?;
            }
            if !used {
                sqlx::query("UPDATE expense_categories SET name = ? WHERE id = ?")
                    .bind(name)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            now = to;
        }
    }
    settle(&mut tx).await?;
    tx.commit().await?;
    Ok(now)
}

// ------------------------------------------------------------------ single payments

#[derive(Debug, Deserialize)]
pub struct NewExpense {
    pub day: String,
    /// Whole units; negative for money received.
    pub amount: f64,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub currency: String,
}

/// The currency most payments are in.
pub async fn main_currency(pool: &SqlitePool) -> anyhow::Result<String> {
    let c: Option<String> = sqlx::query_scalar(
        "SELECT currency FROM expenses GROUP BY currency ORDER BY count(*) DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(c.unwrap_or_else(|| DEFAULT_CURRENCY.into()))
}

pub async fn create(pool: &SqlitePool, e: NewExpense) -> anyhow::Result<i64> {
    let day = chrono::NaiveDate::parse_from_str(&e.day, "%Y-%m-%d")
        .map_err(|_| invalid("invalid date"))?;
    let amount = cents(e.amount)?;
    if amount == 0 {
        return Err(invalid("an amount is required"));
    }
    let currency = match e.currency.trim().to_uppercase() {
        c if c.is_empty() => main_currency(pool).await?,
        c if c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()) => c,
        _ => return Err(invalid("a currency is three letters, like RON")),
    };
    let merchant = merchant_key(&e.description);
    let mut tx = crate::db::write(pool).await?;
    let category = if e.category.trim().is_empty() {
        usual_category(&mut tx, &merchant).await?
    } else {
        category(&mut tx, &e.category).await?
    };
    let next: i64 = sqlx::query_scalar("SELECT COALESCE(max(id), 0) + 1 FROM expenses")
        .fetch_one(&mut *tx)
        .await?;
    let id = sqlx::query_scalar(
        "INSERT INTO expenses (key, day, amount, currency, description, merchant, category_id, by_hand)
         VALUES (?,?,?,?,?,?,?,1) RETURNING id",
    )
    .bind(format!("typed-{next}-{}", now_iso()))
    .bind(day.to_string())
    .bind(amount)
    .bind(currency)
    .bind(e.description.trim())
    .bind(merchant)
    .bind(category)
    .fetch_one(&mut *tx)
    .await?;
    settle(&mut tx).await?;
    tx.commit().await?;
    Ok(id)
}

/// Only what was typed in: an imported payment would come back with the next
/// import of its file.
pub async fn delete(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    let mut tx = crate::db::write(pool).await?;
    let n = sqlx::query("DELETE FROM expenses WHERE id = ? AND import_id IS NULL")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(invalid(
            "only expenses typed in here can be deleted; others belong to their import",
        ));
    }
    settle(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Put a payment in another category; with `like_it`, every payment to the same
/// merchant. Returns how many changed.
pub async fn recategorise(
    pool: &SqlitePool,
    id: i64,
    name: &str,
    like_it: bool,
) -> anyhow::Result<u64> {
    let mut tx = crate::db::write(pool).await?;
    let merchant: String = sqlx::query_scalar("SELECT merchant FROM expenses WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| missing("expense"))?;
    let category = category(&mut tx, name).await?;
    let n = sqlx::query(
        "UPDATE expenses SET category_id = ?1, by_hand = 1
          WHERE id = ?2 OR (?3 AND merchant = ?4 AND merchant <> '' AND category_id <> ?1)",
    )
    .bind(category)
    .bind(id)
    .bind(like_it)
    .bind(merchant)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    settle(&mut tx).await?;
    tx.commit().await?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expenses::detect::{Mapping, find};
    use crate::expenses::table;

    fn read(text: &str) -> Vec<Entry> {
        let wish = Mapping {
            unit: Some("RON".into()),
            ..Default::default()
        };
        find("x.csv", &table::read(text.as_bytes()).unwrap(), &wish)
            .unwrap()
            .entries
    }
    async fn all(p: &SqlitePool) -> Vec<(String, i64, String)> {
        sqlx::query_as(
            "SELECT e.day, e.amount, c.name FROM expenses e JOIN expense_categories c ON c.id = e.category_id ORDER BY e.day, e.id",
        )
        .fetch_all(p)
        .await
        .unwrap()
    }
    async fn cat(p: &SqlitePool, name: &str) -> i64 {
        sqlx::query_scalar("SELECT id FROM expense_categories WHERE name = ?")
            .bind(name)
            .fetch_one(p)
            .await
            .unwrap()
    }

    const JAN: &str = "Date,Description,Amount,Category\n2026-01-05,Coffee 5 to go,12,Food\n2026-01-05,Coffee 5 to go,12,Food\n2026-01-09,Rent,2000,Home\n";

    #[tokio::test]
    async fn importing_again_adds_only_what_is_new() {
        let p = crate::db::open_memory().await.unwrap();
        let s = import(&p, "a.csv", &read(JAN), false).await.unwrap();
        assert_eq!((s.added, s.changed), (3, 0)); // two equal coffees are two payments
        let more = format!("{JAN}2026-02-09,Rent,2000,Home\n");
        assert_eq!(compare(&p, "b.csv", &read(&more)).await.unwrap().0, 3);
        let s = import(&p, "b.csv", &read(&more), false).await.unwrap();
        assert_eq!(
            s,
            Saved {
                added: 1,
                changed: 0,
                removed: 0
            }
        );
        // a file with nothing new leaves no trace
        import(&p, "c.csv", &read(JAN), false).await.unwrap();
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM expense_imports")
            .fetch_one(&p)
            .await
            .unwrap();
        assert_eq!(n, 2);
        // removing the second import leaves the first one whole
        let second: i64 =
            sqlx::query_scalar("SELECT id FROM expense_imports WHERE file_name = 'b.csv'")
                .fetch_one(&p)
                .await
                .unwrap();
        remove_import(&p, second).await.unwrap();
        assert_eq!(all(&p).await.len(), 3);
    }

    #[tokio::test]
    async fn a_newer_version_of_a_file_replaces_the_old_one() {
        let p = crate::db::open_memory().await.unwrap();
        import(&p, "a.csv", &read(JAN), false).await.unwrap();
        let rent: i64 = sqlx::query_scalar("SELECT id FROM expenses WHERE amount = 200000")
            .fetch_one(&p)
            .await
            .unwrap();
        assert_eq!(recategorise(&p, rent, "Housing", false).await.unwrap(), 1);
        // one coffee was a mistake, the other is a treat now, and the rent stays
        let newer = "Date,Description,Amount,Category\n2026-01-05,Coffee 5 to go,12,Treats\n2026-01-09,Rent,2000,Home\n";
        let (_, earlier) = compare(&p, "a.csv", &read(newer)).await.unwrap();
        assert_eq!(earlier.map(|e| (e.payments, e.shared)), Some((3, 2)));
        let s = import(&p, "a.csv", &read(newer), true).await.unwrap();
        assert_eq!(
            s,
            Saved {
                added: 0,
                changed: 1,
                removed: 1
            }
        );
        assert_eq!(
            all(&p).await,
            [
                ("2026-01-05".into(), 1200, "Treats".into()),
                ("2026-01-09".into(), 200000, "Housing".into())
            ]
        );
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM expense_imports")
            .fetch_one(&p)
            .await
            .unwrap();
        assert_eq!(n, 1);
    }

    #[tokio::test]
    async fn a_corrected_monthly_total_is_updated_in_place() {
        let p = crate::db::open_memory().await.unwrap();
        import(
            &p,
            "b.csv",
            &read("Category,Jan 2026,Feb 2026\nFood,900,800\nRent,2000,2000\n"),
            false,
        )
        .await
        .unwrap();
        let s = import(
            &p,
            "b.csv",
            &read("Category,Jan 2026,Feb 2026\nFood,950,800\nRent,2000,2000\n"),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            s,
            Saved {
                added: 0,
                changed: 1,
                removed: 0
            }
        );
        assert_eq!(all(&p).await[0].1, 95000);
    }

    #[tokio::test]
    async fn renamed_and_merged_categories_are_found_again() {
        let p = crate::db::open_memory().await.unwrap();
        import(&p, "a.csv", &read(JAN), false).await.unwrap();
        let (food, home) = (cat(&p, "Food").await, cat(&p, "Home").await);
        let patch = |name: &str| CategoryPatch {
            name: Some(name.into()),
            ..Default::default()
        };
        // a rename keeps the category
        assert_eq!(
            update_category(&p, food, patch("Groceries")).await.unwrap(),
            food
        );
        // a name that exists merges
        assert_eq!(
            update_category(&p, home, patch("groceries")).await.unwrap(),
            food
        );
        let next = "Date,Description,Amount,Category\n2026-03-05,Bread,5,Food\n2026-03-09,Rent,2000,Home\n";
        import(&p, "c.csv", &read(next), false).await.unwrap();
        assert!(
            all(&p)
                .await
                .iter()
                .all(|e| e.2 == "groceries" || e.2 == "Groceries")
        );
        // budgets
        let b = |v| CategoryPatch {
            budget: Some(v),
            ..Default::default()
        };
        update_category(&p, food, b(Some(450.0))).await.unwrap();
        assert!(update_category(&p, food, b(Some(-1.0))).await.is_err());
        assert!(update_category(&p, 999, b(None)).await.is_err());
    }

    #[tokio::test]
    async fn typed_in_expenses_and_guessed_categories() {
        let p = crate::db::open_memory().await.unwrap();
        import(&p, "a.csv", &read(JAN), false).await.unwrap();
        let new = |amount, description: &str| NewExpense {
            day: "2026-01-20".into(),
            amount,
            description: description.into(),
            category: String::new(),
            currency: String::new(),
        };
        let id = create(&p, new(9.5, "Coffee")).await.unwrap();
        assert_eq!(all(&p).await[3], ("2026-01-20".into(), 950, "Food".into())); // like the other coffees
        create(&p, new(3.0, "Mystery")).await.unwrap();
        assert_eq!(all(&p).await[4].2, UNCATEGORISED);
        assert!(create(&p, new(0.0, "x")).await.is_err());
        delete(&p, id).await.unwrap();
        let imported: i64 = sqlx::query_scalar("SELECT min(id) FROM expenses")
            .fetch_one(&p)
            .await
            .unwrap();
        assert!(delete(&p, imported).await.is_err());
        assert_eq!(kind_of("Salariu net"), "income");
        assert_eq!(kind_of("Transfer economii"), "ignore");
        assert_eq!(kind_of("Food"), "expense");
    }
}
