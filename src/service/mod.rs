//! Every change to the second brain goes through here, whether it comes from
//! the web UI or from the assistant. Validation lives in one place, so a
//! local model can never do something the UI would refuse.

pub mod boards;
pub mod expenses;
pub mod files;
pub mod focus;
pub mod library;
pub mod notes;
pub mod tasks;

/// A request that cannot be carried out, as opposed to an internal failure.
/// Travels inside `anyhow::Error`; the web layer downcasts it to a 4xx and the
/// assistant shows the message to the model so it can correct itself.
#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("{0}")]
    Invalid(String),
    #[error("{0} not found")]
    NotFound(&'static str),
}

pub fn invalid(msg: impl Into<String>) -> anyhow::Error {
    Refused::Invalid(msg.into()).into()
}

pub fn missing(what: &'static str) -> anyhow::Error {
    Refused::NotFound(what).into()
}

/// serde helper: tell "field absent" (None) from "field: null" (Some(None)).
pub mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(d).map(Some)
    }

    pub fn serialize<T: Serialize, S: Serializer>(
        v: &Option<Option<T>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        v.as_ref().and_then(Option::as_ref).serialize(s)
    }
}
