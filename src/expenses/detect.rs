//! Finds the payments in a spreadsheet nobody described to us.
//!
//! Three layouts are understood:
//! - a list: one payment per row (date, amount, category, description);
//! - months across: one category per row, one month per column;
//! - categories across: one day or month per row, one category per column.
//!
//! Headings are recognised in English, Romanian and German. What was found is
//! shown before anything is saved, and the columns can be corrected there.

use std::collections::HashSet;

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};

use super::Month;
use super::table::{Cell, Sheet};
use crate::service::invalid;
use crate::text::match_key;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub day: NaiveDate,
    /// Hundredths; positive = spent.
    pub amount: i64,
    pub currency: String,
    pub description: String,
    /// As written in the file, empty when there is none.
    pub category: String,
    /// A total for a category rather than a payment.
    pub is_total: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    List,
    MonthsAcross,
    CategoriesAcross,
}

/// Which column is what, by heading. Empty fields are worked out.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Mapping {
    pub date: Option<String>,
    pub amount: Option<String>,
    /// Money received, when that has a column of its own.
    pub income: Option<String>,
    pub category: Option<String>,
    pub description: Option<String>,
    pub currency: Option<String>,
    /// Spending is written as negative numbers.
    pub negative: Option<bool>,
    /// Currency of amounts that do not name one.
    pub unit: Option<String>,
    /// Sheets to read.
    pub sheets: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
pub struct SheetInfo {
    pub name: String,
    pub shape: Option<Shape>,
    pub entries: usize,
    pub used: bool,
}

#[derive(Debug)]
pub struct Found {
    pub entries: Vec<Entry>,
    pub sheets: Vec<SheetInfo>,
    /// Headings to choose from (lists only).
    pub columns: Vec<String>,
    pub mapping: Mapping,
    pub is_list: bool,
    /// Rows left out, by reason.
    pub skipped: Vec<(&'static str, usize)>,
}

pub fn find(file_name: &str, sheets: &[Sheet], wish: &Mapping) -> anyhow::Result<Found> {
    let mut layouts: Vec<Option<Layout>> = sheets
        .iter()
        .map(|s| Layout::of(s, file_name, wish))
        .collect();
    // A workbook often has a summary next to its list of payments; reading both
    // would count everything twice.
    let has_list = layouts.iter().flatten().any(|l| l.shape == Shape::List);
    let wanted = |i: usize, l: &Layout| match &wish.sheets {
        Some(names) => names.contains(&sheets[i].name),
        None => !has_list || l.shape == Shape::List,
    };
    let mut skipped: Vec<(&'static str, usize)> = vec![];
    let mut infos = vec![];
    let mut raw = vec![];
    let mut main: Option<(usize, usize)> = None; // (entries, sheet)
    for (i, sheet) in sheets.iter().enumerate() {
        let Some(l) = &mut layouts[i] else {
            infos.push(SheetInfo {
                name: sheet.name.clone(),
                shape: None,
                entries: 0,
                used: false,
            });
            continue;
        };
        let used = wanted(i, l);
        let (rows, missed) = l.rows(sheet);
        if used {
            for (why, n) in missed {
                match skipped.iter_mut().find(|(w, _)| *w == why) {
                    Some(s) => s.1 += n,
                    None => skipped.push((why, n)),
                }
            }
            if main.is_none_or(|(n, _)| rows.len() > n) {
                main = Some((rows.len(), i));
            }
        }
        infos.push(SheetInfo {
            name: sheet.name.clone(),
            shape: Some(l.shape),
            entries: rows.len(),
            used,
        });
        if used {
            raw.extend(rows);
        }
    }
    let Some((_, main)) = main else {
        return Err(invalid(
            "no expenses found: the file needs a date, an amount and a category column, or a table of categories by month",
        ));
    };
    let main = layouts[main].take().expect("it has rows");

    // One sign for the whole file: mostly negative means spending is negative.
    let below = raw.iter().filter(|e| e.amount < 0).count();
    let negative = wish
        .negative
        .unwrap_or(main.income.is_none() && below * 2 > raw.len());
    let unit = wish
        .unit
        .as_deref()
        .map(|u| u.trim().to_uppercase())
        .filter(|u| !u.is_empty());
    let unit = unit.or_else(|| most_common(raw.iter().map(|e| e.currency.as_str())));
    let entries: Vec<Entry> = raw
        .into_iter()
        .map(|mut e| {
            if negative {
                e.amount = -e.amount;
            }
            if e.currency.is_empty() {
                e.currency = unit.clone().unwrap_or_default();
            }
            e
        })
        .collect();
    let name = |c: Option<usize>| c.map(|c| main.columns[c].clone());
    Ok(Found {
        mapping: Mapping {
            date: name(main.date),
            amount: name(main.amount),
            income: name(main.income),
            category: name(main.category),
            description: name(main.description),
            currency: name(main.currency),
            negative: Some(negative),
            unit,
            sheets: None,
        },
        is_list: main.shape == Shape::List,
        columns: if main.shape == Shape::List {
            main.columns
        } else {
            vec![]
        },
        entries,
        sheets: infos,
        skipped,
    })
}

fn most_common<'a>(it: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut seen: Vec<(&str, usize)> = vec![];
    for s in it.filter(|s| !s.is_empty()) {
        match seen.iter_mut().find(|(k, _)| *k == s) {
            Some(e) => e.1 += 1,
            None => seen.push((s, 1)),
        }
    }
    seen.into_iter()
        .max_by_key(|(_, n)| *n)
        .map(|(s, _)| s.to_string())
}

// ------------------------------------------------------------------ headings

const DATE: &[&str] = &[
    "date",
    "data",
    "datum",
    "day",
    "zi",
    "ziua",
    "tag",
    "transactiondate",
    "datatranzactiei",
    "datatranzactie",
    "completeddate",
    "bookingdate",
    "buchungsdatum",
    "starteddate",
    "datainregistrarii",
    "valuedate",
    "valutadatum",
    "fecha",
];
const AMOUNT: &[&str] = &[
    "amount",
    "suma",
    "sum",
    "betrag",
    "value",
    "valoare",
    "cost",
    "costs",
    "price",
    "pret",
    "spent",
    "expense",
    "expenses",
    "cheltuiala",
    "cheltuieli",
    "ausgaben",
    "montant",
    "importe",
    "paid",
    "platit",
    "transactionamount",
    "debit",
    "sumadebit",
    "moneyout",
    "paidout",
    "outflow",
    "withdrawal",
    "withdrawals",
    "belastung",
    "lastschrift",
    "iesiri",
    "plati",
    "out",
    "ron",
    "lei",
    "eur",
    "euro",
    "chf",
    "usd",
];
const INCOME: &[&str] = &[
    "credit",
    "sumacredit",
    "moneyin",
    "paidin",
    "inflow",
    "deposit",
    "deposits",
    "gutschrift",
    "intrari",
    "incasari",
    "income",
    "venit",
    "venituri",
    "in",
];
const CATEGORY: &[&str] = &[
    "category",
    "categorie",
    "categoria",
    "kategorie",
    "categories",
    "categorii",
    "expensecategory",
    "expensetype",
    "tipcheltuiala",
    "cat",
    "group",
    "grupa",
    "type",
    "tip",
    "typ",
];
const DESCRIPTION: &[&str] = &[
    "description",
    "descriere",
    "beschreibung",
    "merchant",
    "comerciant",
    "payee",
    "beneficiar",
    "details",
    "detalii",
    "detaliitranzactie",
    "buchungstext",
    "name",
    "nume",
    "denumire",
    "item",
    "what",
    "title",
    "titlu",
    "store",
    "shop",
    "magazin",
    "vendor",
    "furnizor",
    "produs",
    "product",
    "memo",
    "explicatii",
    "note",
    "notes",
    "comment",
    "observatii",
    "text",
];
const CURRENCY: &[&str] = &["currency", "moneda", "valuta", "wahrung", "waehrung", "ccy"];

/// How well a heading fits a role: 0 is best. "Amount (RON)" counts as "Amount".
fn fit(heading: &str, words: &[&str]) -> Option<usize> {
    let plain = heading.split(['(', '[']).next().unwrap_or(heading);
    let key = match_key(plain);
    if key.is_empty() {
        return None;
    }
    words.iter().position(|w| *w == key).or_else(|| {
        // "Amount in RON", "Category name"
        words
            .iter()
            .position(|w| w.len() >= 5 && key.starts_with(w))
            .map(|p| p + words.len())
    })
}

fn best(columns: &[String], words: &[&str], taken: &mut HashSet<usize>) -> Option<usize> {
    let found = (0..columns.len())
        .filter(|c| !taken.contains(c))
        .filter_map(|c| fit(&columns[c], words).map(|f| (f, c)))
        .min()
        .map(|(_, c)| c);
    taken.extend(found);
    found
}

fn is_sum(name: &str) -> bool {
    const SUMS: &[&str] = &[
        "total",
        "totals",
        "totale",
        "totaluri",
        "subtotal",
        "sum",
        "suma",
        "summe",
        "gesamt",
        "average",
        "avg",
        "media",
        "medie",
        "durchschnitt",
    ];
    crate::text::slugify(name)
        .split('-')
        .any(|w| SUMS.contains(&w))
}

// ------------------------------------------------------------------ layout of one sheet

struct Layout {
    shape: Shape,
    header: Option<usize>,
    columns: Vec<String>,
    date: Option<usize>,
    amount: Option<usize>,
    income: Option<usize>,
    category: Option<usize>,
    description: Option<usize>,
    currency: Option<usize>,
    /// (column, month) or (column, category).
    months: Vec<(usize, Month)>,
    names: Vec<(usize, String)>,
    /// For sheets that are about one month and name it only in their title.
    month: Option<Month>,
    year: i32,
}

impl Layout {
    fn of(sheet: &Sheet, file_name: &str, wish: &Mapping) -> Option<Self> {
        let year = year_in(&sheet.name)
            .or_else(|| year_in(file_name))
            .unwrap_or_else(|| chrono::Utc::now().year());
        let width = sheet.rows.iter().map(Vec::len).max().unwrap_or(0);
        let base = |shape, header: Option<usize>| Layout {
            shape,
            header,
            columns: columns(sheet, header, width),
            date: None,
            amount: None,
            income: None,
            category: None,
            description: None,
            currency: None,
            months: vec![],
            names: vec![],
            month: month_in(&Cell::Text(sheet.name.clone()), year),
            year,
        };

        // a list with headings: the row that names the most roles
        let heads = 0..sheet.rows.len().min(30);
        let list = heads
            .clone()
            .filter_map(|h| {
                let mut l = base(Shape::List, Some(h));
                l.assign(wish);
                let roles = [
                    l.date,
                    l.amount,
                    l.income,
                    l.category,
                    l.description,
                    l.currency,
                ]
                .iter()
                .flatten()
                .count();
                let enough = (l.amount.is_some() || l.income.is_some())
                    && (l.date.is_some() || (l.category.is_some() && l.month.is_some()));
                enough.then_some((roles, std::cmp::Reverse(h), l))
            })
            .max_by_key(|(n, h, _)| (*n, *h));
        if let Some((.., l)) = list {
            return Some(l);
        }

        // one month per column
        for h in heads.clone() {
            let months: Vec<(usize, Month)> = sheet.rows[h]
                .iter()
                .enumerate()
                .filter_map(|(c, cell)| month_in(cell, year).map(|m| (c, m)))
                .collect();
            if months.len() >= 2 {
                let mut l = base(Shape::MonthsAcross, Some(h));
                let first = months[0].0;
                let texts = |c: usize| {
                    sheet.rows[h + 1..]
                        .iter()
                        .filter(|r| matches!(r.get(c), Some(Cell::Text(_))))
                        .count()
                };
                l.category = (0..first).max_by_key(|c| (texts(*c), std::cmp::Reverse(*c)));
                l.months = months;
                if l.category.is_some_and(|c| texts(c) > 0) {
                    return Some(l);
                }
            }
        }

        // one category per column, a day or a month per row
        for h in heads {
            let below = &sheet.rows[h + 1..];
            let when = |c: usize| {
                below
                    .iter()
                    .filter(|r| r.get(c).is_some_and(|x| day_of(x, year).is_some()))
                    .count()
            };
            let filled = below
                .iter()
                .filter(|r| r.iter().any(|c| !c.is_empty()))
                .count();
            let Some(date) =
                (0..width.min(3)).find(|c| when(*c) >= 2 && when(*c) * 10 >= filled * 6)
            else {
                continue;
            };
            let names: Vec<(usize, String)> = sheet.rows[h]
                .iter()
                .enumerate()
                .filter(|(c, cell)| {
                    *c > date
                        && matches!(cell, Cell::Text(s) if !is_sum(s))
                        && below
                            .iter()
                            .filter(|r| r.get(*c).is_some_and(|x| amount_of(x).is_some()))
                            .count()
                            > 0
                })
                .map(|(c, cell)| (c, cell.text()))
                .collect();
            if names.len() >= 2 {
                let mut l = base(Shape::CategoriesAcross, Some(h));
                l.date = Some(date);
                l.names = names;
                return Some(l);
            }
        }

        // a list without headings
        let mut l = base(Shape::List, None);
        l.assign(wish);
        l.guess(sheet, width, wish);
        (l.date.is_some() && l.amount.is_some()).then_some(l)
    }

    /// Roles by heading; the user's choices first.
    fn assign(&mut self, wish: &Mapping) {
        let mut taken = HashSet::new();
        // Some("") means "there is none"
        let mut pick =
            |chosen: &Option<String>, words: &[&str], cols: &[String]| match chosen.as_deref() {
                Some("") => None,
                Some(name) if cols.iter().any(|c| c == name) => {
                    let c = cols.iter().position(|c| c == name);
                    taken.extend(c);
                    c
                }
                _ => best(cols, words, &mut taken),
            };
        self.date = pick(&wish.date, DATE, &self.columns);
        self.amount = pick(&wish.amount, AMOUNT, &self.columns);
        self.income = pick(&wish.income, INCOME, &self.columns);
        self.category = pick(&wish.category, CATEGORY, &self.columns);
        self.description = pick(&wish.description, DESCRIPTION, &self.columns);
        self.currency = pick(&wish.currency, CURRENCY, &self.columns);
    }

    /// Roles by content, for what the headings left open.
    fn guess(&mut self, sheet: &Sheet, width: usize, wish: &Mapping) {
        let open = |choice: &Option<String>| choice.as_deref() != Some("");
        let col = |c: usize| {
            sheet
                .rows
                .iter()
                .filter_map(move |r| r.get(c))
                .filter(|x| !x.is_empty())
        };
        let share = |c: usize, f: &dyn Fn(&Cell) -> bool| {
            let n = col(c).count();
            n > 0 && col(c).filter(|x| f(x)).count() * 10 >= n * 8
        };
        let year = self.year;
        let mut free: Vec<usize> = (0..width).collect();
        let mut take = |slot: &mut Option<usize>, found: Option<usize>, open: bool| {
            if slot.is_none() && open {
                *slot = found;
            }
            free.retain(|c| Some(*c) != *slot);
            free.clone()
        };
        let free = take(
            &mut self.date,
            (0..width).find(|c| share(*c, &|x| day_of(x, year).is_some())),
            open(&wish.date),
        );
        let free = take(
            &mut self.amount,
            free.into_iter()
                .find(|c| share(*c, &|x| amount_of(x).is_some())),
            open(&wish.amount),
        );
        let words: Vec<(usize, usize, usize)> = free
            .into_iter()
            .filter(|c| {
                share(*c, &|x| {
                    matches!(x, Cell::Text(_)) && amount_of(x).is_none()
                })
            })
            .map(|c| {
                (
                    c,
                    col(c).map(Cell::text).collect::<HashSet<_>>().len(),
                    col(c).count(),
                )
            })
            .collect();
        // categories repeat, descriptions mostly do not
        let category = words
            .iter()
            .filter(|(_, d, n)| *d >= 2 && d * 2 <= *n)
            .min_by_key(|(_, d, _)| *d)
            .map(|w| w.0);
        take(&mut self.category, category, open(&wish.category));
        let rest = words
            .iter()
            .filter(|w| Some(w.0) != self.category)
            .max_by_key(|w| w.1)
            .map(|w| w.0);
        take(&mut self.description, rest, open(&wish.description));
    }

    /// The payments, with the signs as written, and how many rows had none.
    fn rows(&self, sheet: &Sheet) -> (Vec<Entry>, Vec<(&'static str, usize)>) {
        let body = &sheet.rows[self.header.map_or(0, |h| h + 1)..];
        let mut out = vec![];
        let (mut no_date, mut no_amount) = (0, 0);
        let heading = |c: usize| currency_in(&self.columns[c]).unwrap_or_default();
        match self.shape {
            Shape::List => {
                let written = body.iter().filter_map(|r| match r.get(self.date?) {
                    Some(Cell::Text(s)) => Some(s.as_str()),
                    _ => None,
                });
                let day_first = day_comes_first(written);
                for r in body {
                    let cell = |c: Option<usize>| c.and_then(|c| r.get(c)).unwrap_or(&Cell::Empty);
                    if r.iter().all(Cell::is_empty)
                        || (self.date.is_none() && is_sum(&cell(self.category).text()))
                    {
                        continue;
                    }
                    let (out_, in_) = (amount_of(cell(self.amount)), amount_of(cell(self.income)));
                    let label = cell(self.category).text()
                        + &cell(self.description).text()
                        + &cell(self.date).text();
                    let day = match cell(self.date) {
                        Cell::Empty if self.date.is_none() => self.month.map(Month::first_day),
                        c => read_day(c, day_first)
                            .or_else(|| month_in(c, self.year).map(Month::first_day)),
                    };
                    let Some(day) = day else {
                        // a totals row is not a mistake
                        if (out_.is_some() || in_.is_some()) && !is_sum(&label) {
                            no_date += 1;
                        }
                        continue;
                    };
                    if out_.is_none() && in_.is_none() {
                        no_amount += 1;
                        continue;
                    }
                    let unit = [&out_, &in_]
                        .into_iter()
                        .flatten()
                        .find_map(|a| a.1.clone());
                    let mut currency = cell(self.currency).text().trim().to_uppercase();
                    if currency.is_empty() {
                        currency = unit.unwrap_or_else(|| {
                            self.amount.or(self.income).map(heading).unwrap_or_default()
                        });
                    }
                    let currency = currency_in(&currency).unwrap_or(currency);
                    let spent = out_.map_or(0, |a| a.0);
                    let amount = match (self.income, in_) {
                        // two columns: the signs are in the headings
                        (Some(_), got) => spent.abs() - got.map_or(0, |a| a.0.abs()),
                        (None, _) => spent,
                    };
                    if amount == 0 {
                        continue;
                    }
                    out.push(Entry {
                        day,
                        amount,
                        currency,
                        description: tidy(&cell(self.description).text()),
                        category: tidy(&cell(self.category).text()),
                        is_total: false,
                    });
                }
            }
            Shape::MonthsAcross => {
                for r in body {
                    let name = tidy(
                        &self
                            .category
                            .and_then(|c| r.get(c))
                            .map(Cell::text)
                            .unwrap_or_default(),
                    );
                    if name.is_empty() || is_sum(&name) {
                        continue;
                    }
                    for (c, month) in &self.months {
                        self.total(r.get(*c), month.first_day(), &name, &mut out);
                    }
                }
            }
            Shape::CategoriesAcross => {
                for r in body {
                    let Some(day) = self
                        .date
                        .and_then(|c| r.get(c))
                        .and_then(|c| day_of(c, self.year))
                    else {
                        continue;
                    };
                    for (c, name) in &self.names {
                        self.total(r.get(*c), day, name, &mut out);
                    }
                }
            }
        }
        let skipped = [
            ("without a date", no_date),
            ("without an amount", no_amount),
        ];
        (out, skipped.into_iter().filter(|s| s.1 > 0).collect())
    }

    fn total(&self, cell: Option<&Cell>, day: NaiveDate, category: &str, out: &mut Vec<Entry>) {
        if let Some((amount, currency)) = cell.and_then(amount_of).filter(|a| a.0 != 0) {
            out.push(Entry {
                day,
                amount,
                currency: currency.unwrap_or_default(),
                description: String::new(),
                category: tidy(category),
                is_total: true,
            });
        }
    }
}

/// Headings made unique, "Column 3" where there is none.
fn columns(sheet: &Sheet, header: Option<usize>, width: usize) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for c in 0..width {
        let text = header
            .and_then(|h| sheet.rows[h].get(c))
            .map(|x| tidy(&x.text()))
            .unwrap_or_default();
        let mut name = if text.is_empty() {
            format!("Column {}", c + 1)
        } else {
            text
        };
        if out.contains(&name) {
            name = format!("{name} ({})", c + 1);
        }
        out.push(name);
    }
    out
}

fn tidy(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ------------------------------------------------------------------ amounts

const CURRENCIES: &[(&str, &str)] = &[
    ("RON", "RON"),
    ("LEI", "RON"),
    ("LEU", "RON"),
    ("EUR", "EUR"),
    ("EURO", "EUR"),
    ("€", "EUR"),
    ("CHF", "CHF"),
    ("FR", "CHF"),
    ("USD", "USD"),
    ("$", "USD"),
    ("GBP", "GBP"),
    ("£", "GBP"),
    ("HUF", "HUF"),
    ("PLN", "PLN"),
    ("CZK", "CZK"),
    ("BGN", "BGN"),
    ("SEK", "SEK"),
    ("NOK", "NOK"),
    ("DKK", "DKK"),
    ("MDL", "MDL"),
];

/// The currency a heading or an amount names, if any.
fn currency_in(s: &str) -> Option<String> {
    let up = s.to_uppercase();
    up.split(|c: char| !c.is_alphabetic() && !"€$£".contains(c))
        .filter(|w| !w.is_empty())
        .find_map(|w| CURRENCIES.iter().find(|(k, _)| *k == w))
        .map(|(_, code)| code.to_string())
}

/// Hundredths, and the currency if the cell names it.
fn amount_of(c: &Cell) -> Option<(i64, Option<String>)> {
    match c {
        Cell::Number(n) if n.abs() < 1e12 => Some(((n * 100.0).round() as i64, None)),
        Cell::Text(s) => read_amount(s),
        _ => None,
    }
}

/// "1.234,56 lei", "(45.00)", "1'234.50", "-€12", "45,5-"
fn read_amount(s: &str) -> Option<(i64, Option<String>)> {
    let s = s.trim();
    let letters: String = s
        .chars()
        .filter(|c| c.is_alphabetic() || "€$£".contains(*c))
        .collect();
    let currency = match letters.as_str() {
        "" => None,
        // any other word means this is not an amount
        l => Some(currency_in(l)?),
    };
    let negative = s.contains(['-', '−', '–']) || (s.starts_with('(') && s.ends_with(')'));
    let mut digits = String::new();
    for c in s.chars() {
        match c {
            '0'..='9' | '.' | ',' => digits.push(c),
            '\'' | '’' | '(' | ')' | '+' | '-' | '−' | '–' | '*' => {}
            c if c.is_whitespace() || c.is_alphabetic() || "€$£".contains(c) => {}
            _ => return None, // a date, a time, a percentage
        }
    }
    let digits = digits.trim_matches(['.', ',']);
    if s.matches(['-', '−', '–']).count() > 1 || !digits.contains(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    let last = digits.rfind(['.', ',']);
    let decimal = last.filter(|i| {
        let sep = &digits[*i..=*i];
        let other = if sep == "." { "," } else { "." };
        let after = digits.len() - i - 1;
        // the last of two kinds, or a single one not followed by a group of three
        digits.contains(other)
            || (digits.matches(sep).count() == 1 && (after != 3 || digits.starts_with("0")))
    });
    let clean = |t: &str| t.replace(['.', ','], "");
    let text = match decimal {
        Some(i) => format!("{}.{}", clean(&digits[..i]), clean(&digits[i..])),
        None => clean(digits),
    };
    let v: f64 = text.parse().ok().filter(|v: &f64| *v < 1e12)?;
    let cents = (v * 100.0).round() as i64;
    Some((if negative { -cents } else { cents }, currency))
}

// ------------------------------------------------------------------ dates

const MONTHS: [&[&str]; 12] = [
    &["jan", "january", "ian", "ianuarie", "januar"],
    &["feb", "february", "februarie", "februar"],
    &["mar", "march", "martie", "marz", "maerz", "mrz"],
    &["apr", "april", "aprilie"],
    &["may", "mai"],
    &["jun", "june", "iun", "iunie", "juni"],
    &["jul", "july", "iul", "iulie", "juli"],
    &["aug", "august"],
    &["sep", "sept", "september", "septembrie"],
    &["oct", "october", "octombrie", "okt", "oktober"],
    &["nov", "november", "noi", "noiembrie"],
    &["dec", "december", "decembrie", "dez", "dezember"],
];

fn month_name(word: &str) -> Option<u32> {
    let k = match_key(word);
    MONTHS
        .iter()
        .position(|names| names.contains(&k.as_str()))
        .map(|i| i as u32 + 1)
}

fn words(s: &str) -> Vec<&str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect()
}

fn full_year(w: &str) -> Option<i32> {
    let n: i32 = w.parse().ok()?;
    match w.len() {
        4 if (1990..2100).contains(&n) => Some(n),
        2 => Some(2000 + n),
        _ => None,
    }
}

fn year_in(s: &str) -> Option<i32> {
    words(s)
        .into_iter()
        .filter(|w| w.len() == 4)
        .find_map(full_year)
}

/// "Dec", "Decembrie 2026", "2026-12", "12/2026", or a date cell.
fn month_in(c: &Cell, year: i32) -> Option<Month> {
    let s = match c {
        Cell::Day(d) => return Some(Month::of(*d)),
        Cell::Text(s) => s,
        _ => return None,
    };
    match words(s)[..] {
        [m] => Some(Month::new(year, month_name(m)?)),
        [a, b] => {
            let pair = |y: &str, m: &str| {
                let month = month_name(m).or_else(|| m.parse().ok().filter(|_| y.len() == 4))?;
                (1..=12)
                    .contains(&month)
                    .then_some(Month::new(full_year(y)?, month))
            };
            pair(b, a).or_else(|| pair(a, b))
        }
        _ => None,
    }
}

fn day_of(c: &Cell, year: i32) -> Option<NaiveDate> {
    read_day(c, true).or_else(|| month_in(c, year).map(Month::first_day))
}

fn read_day(c: &Cell, day_first: bool) -> Option<NaiveDate> {
    match c {
        Cell::Day(d) => Some(*d),
        // an Excel date that lost its format
        Cell::Number(n) if (32_874.0..73_051.0).contains(n) => {
            NaiveDate::from_ymd_opt(1899, 12, 30)?.checked_add_days(chrono::Days::new(*n as u64))
        }
        Cell::Text(s) => parse_day(s, day_first),
        _ => None,
    }
}

/// Any usual way to write a date; a time after it is ignored.
fn parse_day(s: &str, day_first: bool) -> Option<NaiveDate> {
    let all = words(s);
    // leave out weekdays and such
    let w: Vec<&str> = all
        .into_iter()
        .filter(|w| w.starts_with(|c: char| c.is_ascii_digit()) || month_name(w).is_some())
        .collect();
    let num = |s: &str| {
        s.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse::<u32>()
            .ok()
    };
    match w[..] {
        [one] if one.len() == 8 => NaiveDate::parse_from_str(one, "%Y%m%d").ok(),
        [a, b, c, ..] => {
            let c = c.split(['T', 't']).next().unwrap_or(c);
            if a.len() == 4 {
                return NaiveDate::from_ymd_opt(
                    full_year(a)?,
                    month_name(b).or_else(|| num(b))?,
                    num(c)?,
                );
            }
            let year = full_year(c)?;
            let (month, day) = match (month_name(a), month_name(b)) {
                (Some(m), _) => (m, num(b)?),
                (_, Some(m)) => (m, num(a)?),
                _ if day_first => (num(b)?, num(a)?),
                _ => (num(a)?, num(b)?),
            };
            NaiveDate::from_ymd_opt(year, month, day)
        }
        _ => None,
    }
}

/// 3/4/2026: is it in April or in March? One date with a number over 12
/// settles it for the whole column; otherwise the day comes first, as in Europe.
fn day_comes_first<'a>(dates: impl Iterator<Item = &'a str>) -> bool {
    for d in dates {
        if let [a, b, _, ..] = words(d)[..]
            && let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>())
        {
            if (13..=31).contains(&a) {
                return true;
            }
            if (13..=31).contains(&b) && a <= 12 {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expenses::table;

    fn csv(file: &str, text: &str) -> Found {
        find(
            file,
            &table::read(text.as_bytes()).unwrap(),
            &Mapping::default(),
        )
        .unwrap()
    }
    fn brief(f: &Found) -> Vec<(String, i64, &str, &str, &str)> {
        f.entries
            .iter()
            .map(|e| {
                (
                    e.day.to_string(),
                    e.amount,
                    e.currency.as_str(),
                    e.category.as_str(),
                    e.description.as_str(),
                )
            })
            .collect()
    }

    #[test]
    fn amounts() {
        let ok = |s: &str| read_amount(s).unwrap_or_else(|| panic!("{s}"));
        for (s, want) in [
            ("1.234,56", 123456),
            ("1,234.56", 123456),
            ("1'234.50", 123450),
            ("1 234,5", 123450),
            ("1.234", 123400),
            ("1,234,567", 123456700),
            ("12.5", 1250),
            ("0.125", 13),
            ("(45.00)", -4500),
            ("-45", -4500),
            ("45,00-", -4500),
            ("−3,20", -320),
            ("+7", 700),
        ] {
            assert_eq!(ok(s), (want, None), "{s}");
        }
        assert_eq!(ok("45,00 lei"), (4500, Some("RON".into())));
        assert_eq!(ok("CHF 12.50"), (1250, Some("CHF".into())));
        assert_eq!(ok("-€3"), (-300, Some("EUR".into())));
        for s in [
            "",
            "-",
            "Kaufland",
            "Card 1234",
            "24/12/2026",
            "2026-12-24",
            "10:30",
            "5%",
        ] {
            assert!(read_amount(s).is_none(), "{s}");
        }
    }

    #[test]
    fn dates() {
        let ok = |s: &str| {
            parse_day(s, true)
                .unwrap_or_else(|| panic!("{s}"))
                .to_string()
        };
        for s in [
            "2026-12-04",
            "2026-12-04 10:33:00",
            "2026-12-04T10:33:00Z",
            "2026/12/04",
            "04.12.2026",
            "4/12/26",
            "20261204",
            "4 Dec 2026",
            "Dec 4, 2026",
            "Fri, 4 December 2026",
            "4 decembrie 2026",
            "4th Dec 2026",
        ] {
            assert_eq!(ok(s), "2026-12-04", "{s}");
        }
        assert_eq!(
            parse_day("12/04/2026", false).unwrap().to_string(),
            "2026-12-04"
        );
        assert!(parse_day("31.02.2026", true).is_none() && parse_day("soon", true).is_none());
        assert_eq!(
            read_day(&Cell::Number(46360.0), true).unwrap().to_string(),
            "2026-12-04"
        );
        assert!(!day_comes_first(["3/4/2026", "3/14/2026"].into_iter()));
        assert!(day_comes_first(["3/4/2026"].into_iter()));
        let m = |s: &str| month_in(&Cell::Text(s.into()), 2026).map(|m| m.to_string());
        for s in [
            "Dec",
            "decembrie",
            "Dec 26",
            "Dez 2026",
            "2026-12",
            "12/2026",
            "December",
        ] {
            assert_eq!(m(s).as_deref(), Some("2026-12"), "{s}");
        }
        for s in ["Food", "Total", "12", "13/2026", "May be later"] {
            assert_eq!(m(s), None, "{s}");
        }
    }

    #[test]
    fn a_romanian_bank_export_with_two_amount_columns() {
        let f = csv(
            "extras.csv",
            "Extras de cont;;;;\n\nData;Descriere;Categorie;Debit;Credit\n\
             03.12.2026;POS Kaufland;Mâncare;1.234,56;\n04.12.2026;Salariu ACME;Venit;;9.000,00\nTotal;;;1.234,56;9.000,00\n",
        );
        assert!(f.is_list && f.skipped.is_empty());
        assert_eq!(
            brief(&f),
            [
                ("2026-12-03".into(), 123456, "", "Mâncare", "POS Kaufland"),
                ("2026-12-04".into(), -900000, "", "Venit", "Salariu ACME"),
            ]
        );
        assert_eq!(f.mapping.income.as_deref(), Some("Credit"));
    }

    #[test]
    fn signs_and_american_dates() {
        let text = "Date,Merchant,Amount (USD),Category\n12/14/2026,Cafe,-4.50,Food\n12/3/2026,Rent,-900,Home\n12/1/2026,Pay,\"3,000\",Salary\n";
        let f = csv("x.csv", text);
        assert_eq!(f.mapping.negative, Some(true));
        assert_eq!(
            brief(&f)[0],
            ("2026-12-14".into(), 450, "USD", "Food", "Cafe")
        );
        assert_eq!(brief(&f)[1].0, "2026-12-03");
        assert_eq!(brief(&f)[2].1, -300000);
        // and a personal list, where spending is simply positive
        let f = csv(
            "y.csv",
            "Date,What,Cost,Category\n2026-12-01,Shoes,300,Clothes\n2026-12-02,Returned shoes,-300,Clothes\n2026-12-03,Bus,3,Travel\n",
        );
        assert_eq!(f.mapping.negative, Some(false));
        assert_eq!(brief(&f)[1].1, -30000);
    }

    #[test]
    fn months_across_and_categories_across() {
        let f = csv(
            "Budget 2025.csv",
            "Category,Jan,Feb,Mar,Total\nHousing,,,,\nRent,2000,2000,2100,6100\nFood,900.50,,870,1770.5\nTotal,2900.5,2000,2970,7870.5\n",
        );
        assert_eq!(f.entries.len(), 5);
        assert_eq!(brief(&f)[0], ("2025-01-01".into(), 200000, "", "Rent", ""));
        assert_eq!(brief(&f)[4], ("2025-03-01".into(), 87000, "", "Food", ""));
        assert!(f.entries.iter().all(|e| e.is_total));

        let f = csv(
            "b.csv",
            "Luna;Chirie;Mâncare;Total\nIanuarie 2026;2000;900;2900\nFebruarie 2026;2000;850;2850\n",
        );
        assert_eq!(f.entries.len(), 4);
        assert_eq!(
            brief(&f)[3],
            ("2026-02-01".into(), 85000, "", "Mâncare", "")
        );
    }

    #[test]
    fn no_headings_and_corrections() {
        let text = "2026-12-01,12.50,Food,Lunch\n2026-12-02,30,Travel,Train to Cluj\n2026-12-03,9,Food,Coffee\n2026-12-04,20,Travel,Taxi\n";
        let f = csv("x.csv", text);
        assert_eq!(
            brief(&f)[1],
            ("2026-12-02".into(), 3000, "", "Travel", "Train to Cluj")
        );
        let wish = Mapping {
            category: Some("Column 4".into()),
            description: Some(String::new()),
            negative: Some(true),
            unit: Some("eur".into()),
            ..Default::default()
        };
        let f = find("x.csv", &table::read(text.as_bytes()).unwrap(), &wish).unwrap();
        assert_eq!(
            brief(&f)[1],
            ("2026-12-02".into(), -3000, "EUR", "Train to Cluj", "")
        );
        let e = find(
            "x.csv",
            &table::read(b"hello,world\nfoo,bar\n").unwrap(),
            &Mapping::default(),
        );
        assert!(e.unwrap_err().to_string().contains("no expenses found"));
    }

    #[test]
    fn a_summary_sheet_is_not_counted_twice_and_sheets_can_be_months() {
        let sheet = |name: &str, text: &str| table::Sheet {
            name: name.into(),
            rows: table::read(text.as_bytes()).unwrap().remove(0).rows,
        };
        let list = "Date,Amount,Category\n2026-01-02,10,Food\n2026-02-02,20,Food\n";
        let summary = "Category,Jan,Feb\nFood,10,20\n";
        let f = find(
            "a.xlsx",
            &[sheet("Summary", summary), sheet("Payments", list)],
            &Mapping::default(),
        )
        .unwrap();
        assert_eq!(f.entries.len(), 2);
        assert_eq!(
            f.sheets.iter().map(|s| s.used).collect::<Vec<_>>(),
            [false, true]
        );

        let month = "Category,Amount\nFood,10\nRent,500\nTotal,510\n";
        let f = find(
            "Budget 2026.xlsx",
            &[sheet("Ianuarie", month), sheet("Februarie", month)],
            &Mapping::default(),
        )
        .unwrap();
        assert_eq!(f.entries.len(), 4);
        assert_eq!(brief(&f)[2], ("2026-02-01".into(), 1000, "", "Food", ""));
    }
}
