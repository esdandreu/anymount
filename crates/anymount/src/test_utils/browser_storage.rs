use crate::{
    domain::{ConnectStorageError, Storage, StorageConnector},
    drivers::adapters::JsStorageConnector,
    storages::LocalStorage,
};
use js_sys::{Array, Function, Map};
use wasm_bindgen::{JsCast, JsValue};

pub fn browser_storage(handle: JsValue) -> Box<dyn Storage> {
    Box::new(LocalStorage::from_directory_handle(handle))
}

pub fn browser_connector(handle: JsValue) -> JsStorageConnector {
    JsStorageConnector::from_test_connector(Box::new(HandleConnector(handle)))
}

struct HandleConnector(JsValue);

#[async_trait::async_trait(?Send)]
impl StorageConnector for HandleConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(browser_storage(self.0.clone()))
    }
}

pub fn mock_directory_handle_store() -> (Function, Map) {
    let fixture: Array = Function::new_no_args(
        r#"
        const previous = Object.getOwnPropertyDescriptor(globalThis, 'indexedDB');
        const handles = new Map();
        let upgraded = false;
        const database = {
            createObjectStore(name) {
                if (name !== 'directory-handles' || upgraded) throw new Error('unexpected upgrade');
                upgraded = true;
            },
            transaction(name, mode) {
                if (name !== 'directory-handles' || !upgraded) throw new Error('missing object store');
                const transaction = { objectStore() {
                    return {
                        get(key) {
                            if (mode !== 'readonly') throw new Error('wrong mode for get');
                            const request = {};
                            queueMicrotask(() => {
                                if (key === 'unavailable') return transaction.onabort();
                                request.result = handles.get(key);
                                transaction.oncomplete();
                            });
                            return request;
                        },
                        put(value, key) {
                            if (mode !== 'readwrite') throw new Error('wrong mode for put');
                            queueMicrotask(() => {
                                if (key === 'aborted') return transaction.onabort();
                                handles.set(key, value);
                                transaction.oncomplete();
                            });
                            return {};
                        }
                    };
                } };
                return transaction;
            },
            close() {}
        };
        Object.defineProperty(globalThis, 'indexedDB', { configurable: true, value: {
            open(name, version) {
                if (name !== 'anymount-browser' || version !== 1) throw new Error('unexpected database');
                const request = { result: database };
                queueMicrotask(() => {
                    if (!upgraded) request.onupgradeneeded();
                    request.onsuccess();
                });
                return request;
            }
        } });
        const restore = () => {
            if (previous) Object.defineProperty(globalThis, 'indexedDB', previous);
            else delete globalThis.indexedDB;
        };
        return [restore, handles];
        "#,
    )
    .call0(&JsValue::UNDEFINED)
    .expect("install directory handle store")
    .unchecked_into();
    (
        fixture.get(0).unchecked_into(),
        fixture.get(1).unchecked_into(),
    )
}
