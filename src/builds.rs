use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::manifest::Digest;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proof {
    pub inputs: Digest,
    pub output: Digest,
}

pub type Proofs = BTreeMap<String, Proof>;

#[derive(Clone, Default)]
pub struct Builds(Arc<Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<Proofs>>>>>);

impl Builds {
    pub fn of(&self, checkout: &str) -> Arc<tokio::sync::Mutex<Proofs>> {
        let mut checkouts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        checkouts.entry(checkout.to_string()).or_default().clone()
    }
}
