#![no_std]
#![cfg_attr(not(test), feature(alloc_error_handler))]

use miden::{StorageValue, Word, component, component_storage};

#[component_storage]
struct PriceReaderStorage {
    /// The note packs the BTC/USD median into the first element of the word.
    #[storage(description = "BTC/USD median with eight decimal places")]
    price: StorageValue<Word>,
}

#[component]
trait PriceReader {
    #[account_procedure]
    fn set_price(&mut self, price: Word);
}

#[component]
impl PriceReader for PriceReaderStorage {
    fn set_price(&mut self, price: Word) {
        self.price.set(price);
    }
}
