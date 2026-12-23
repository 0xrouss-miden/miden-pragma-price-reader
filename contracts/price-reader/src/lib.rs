#![no_std]
#![cfg_attr(not(test), feature(alloc_error_handler))]

//! Minimal account component that persists the price returned by the Pragma note.

use miden::{StorageValue, Word, component, component_storage};

/// Persistent state owned by the Price Reader account that consumes the Pragma note.
#[component_storage]
struct PriceReaderStorage {
    /// Latest raw oracle response as `[median_price, 0, 0, 0]`; initialized to the zero word.
    #[storage(description = "latest raw Pragma price")]
    price: StorageValue<Word>,
}

/// Interface exported by the component and callable while the Price Reader account is active.
#[component]
trait PriceReader {
    /// Persists the result word that the note obtained from Pragma.
    #[account_procedure]
    fn set_price(&mut self, price: Word);
}

#[component]
impl PriceReader for PriceReaderStorage {
    /// Replaces the previous price; this example does not need to return or inspect the old value.
    fn set_price(&mut self, price: Word) {
        // `StorageValue::set` returns the previous word, which is intentionally discarded here.
        let _previous_price = self.price.set(price);
    }
}
