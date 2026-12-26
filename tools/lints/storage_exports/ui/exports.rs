#![allow(dead_code, unused_imports)]

mod domain {
    mod storage {
        pub trait Storage {}
    }
    pub use storage::Storage;
}

pub mod storages {
    mod provider {
        pub struct RealStorage;
        impl crate::domain::Storage for RealStorage {}

        pub struct Config {}
        pub trait Storage {}
        impl Storage for Config {}
    }

    pub use provider::{Config as FakeStorage, RealStorage as Renamed};
    pub type Alias = Renamed;
    pub type NotStorage = u32;

    pub(crate) struct InternalHelper {}
    pub mod public_provider {}
    pub fn construct() -> Renamed {
        Renamed
    }

    mod globbed {
        pub struct Helper {}
        pub struct AnotherStorage {}
        impl crate::domain::Storage for AnotherStorage {}
    }
    pub use globbed::*;

    pub struct Generic<T: Copy>(T);
    impl<T: Copy> crate::domain::Storage for Generic<T> {}

    pub struct StaticOnly<'a> {
        _name: &'a str,
    }
    impl crate::domain::Storage for StaticOnly<'static> {}
}

mod unrelated {
    pub fn allowed() {}
}

fn main() {}
