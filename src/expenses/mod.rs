//! Expenses: reading spreadsheets (`table`, `detect`) and making sense of the
//! numbers (`report`). Saving is in `service::expenses`.

pub mod detect;
pub mod report;
pub mod table;

use std::fmt;

use chrono::{Datelike, NaiveDate};

/// A calendar month, counted so that arithmetic is plain addition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month(i32);

impl Month {
    pub fn new(year: i32, month: u32) -> Self {
        Self(year * 12 + month as i32 - 1)
    }
    pub fn of(d: NaiveDate) -> Self {
        Self::new(d.year(), d.month())
    }
    /// "2026-12", also from the start of a full date.
    pub fn parse(s: &str) -> Option<Self> {
        let d = NaiveDate::parse_from_str(&format!("{}-01", s.get(..7)?), "%Y-%m-%d").ok()?;
        Some(Self::of(d))
    }
    pub fn first_day(self) -> NaiveDate {
        NaiveDate::from_ymd_opt(self.0.div_euclid(12), self.0.rem_euclid(12) as u32 + 1, 1)
            .expect("a valid month")
    }
    pub fn plus(self, n: i32) -> Self {
        Self(self.0 + n)
    }
    /// Months from `self` to `later`.
    pub fn until(self, later: Self) -> i32 {
        later.0 - self.0
    }
    pub fn days(self) -> i64 {
        (self.plus(1).first_day() - self.first_day()).num_days()
    }
    pub fn short(self) -> String {
        self.first_day().format("%b").to_string()
    }
    pub fn long(self) -> String {
        self.first_day().format("%B %Y").to_string()
    }
}

impl fmt::Display for Month {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.first_day().format("%Y-%m"))
    }
}

/// 1234567 -> "12,346": whole units, for totals.
pub fn whole(cents: i64) -> String {
    group((cents as f64 / 100.0).round() as i64)
}

/// 1234567 -> "12,345.67", for single payments.
pub fn exact(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let c = cents.unsigned_abs();
    format!("{sign}{}.{:02}", group((c / 100) as i64), c % 100)
}

fn group(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::from(if n < 0 { "-" } else { "" });
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// What a payment's description is about, without card numbers, cities' codes
/// and bank jargon: "POS KAUFLAND 1140 BUCURESTI RO" -> "kaufland bucuresti".
pub fn merchant_key(description: &str) -> String {
    const NOISE: &[&str] = &[
        "pos",
        "card",
        "cardul",
        "plata",
        "payment",
        "purchase",
        "tranzactie",
        "transaction",
        "comerciant",
        "terminal",
        "ecom",
        "visa",
        "mastercard",
        "debit",
        "credit",
        "transfer",
        "catre",
        "to",
        "from",
        "the",
        "la",
        "de",
        "cu",
        "at",
        "srl",
        "sa",
        "ab",
        "sca",
        "scs",
        "ltd",
        "gmbh",
        "ag",
        "inc",
        "llc",
        "bv",
        "www",
        "http",
        "https",
        "com",
        "ro",
        "ch",
        "rou",
        "che",
        "eur",
        "ron",
        "chf",
        "usd",
        "ref",
        "nr",
        "no",
        "id",
    ];
    crate::text::slugify(description)
        .split('-')
        .filter(|w| w.len() > 1 && !w.bytes().any(|b| b.is_ascii_digit()) && !NOISE.contains(w))
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months() {
        let dec = Month::new(2026, 12);
        assert_eq!(dec.to_string(), "2026-12");
        assert_eq!(dec.plus(1).to_string(), "2027-01");
        assert_eq!(dec.plus(-12).long(), "December 2025");
        assert_eq!(Month::parse("2026-02-14").unwrap().days(), 28);
        assert_eq!(Month::parse("2026-01").unwrap().until(dec), 11);
        assert!(Month::parse("soon").is_none() && Month::parse("2026-13").is_none());
    }

    #[test]
    fn money() {
        assert_eq!(whole(1_234_567), "12,346");
        assert_eq!(whole(-99_950), "-1,000");
        assert_eq!(exact(1_234_507), "12,345.07");
        assert_eq!(exact(-5), "-0.05");
    }

    #[test]
    fn merchants() {
        assert_eq!(
            merchant_key("POS KAUFLAND 1140 BUCURESTI RO"),
            "kaufland bucuresti"
        );
        assert_eq!(merchant_key("Netflix.com"), "netflix");
        assert_eq!(merchant_key("NETFLIX.COM 866-579"), "netflix");
        assert_eq!(merchant_key("Plată card 4412"), "");
    }
}
