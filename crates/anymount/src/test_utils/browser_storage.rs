use crate::{domain::Storage, storages::LocalStorage};
use std::rc::Rc;
use wasm_bindgen::JsValue;

pub fn browser_storage(handle: JsValue) -> Rc<dyn Storage> {
    Rc::new(LocalStorage::from_directory_handle(handle))
}
