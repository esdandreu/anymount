#![allow(dead_code)]

trait ThreadSafe: Sync {}
trait AliasedBound: ThreadSafe {}
trait Send {}

mod domain {
    use std::marker::Send as Transfer;

    pub trait Direct: Transfer {}
    pub trait Inherited: crate::AliasedBound {}

    pub trait Operations {
        type Item: Sync;
        fn accept(&self, value: Box<dyn FnOnce() + Transfer>);
        fn run<T>(&self) where T: Sync;
        fn start(&self) -> impl Future<Output = ()> + Transfer;
    }

    pub trait Generic<'a, T, const N: usize> {}
    pub trait Borrowing<'a> {
        type Entries<'b>: Iterator<Item = &'b str> where Self: 'b;
    }
    trait Private<T> {}
    pub trait NotTheMarker: crate::Send {}
    pub struct Data<T>(T);

    pub trait WithDefaultBody {
        fn work(&self) {
            fn requires_sync<T: Sync>() {}
            requires_sync::<u8>();
        }
    }

    mod storage {
        pub trait StorageConnector: Send + Sync {
            fn added_constraint<T: Send>(&self);
        }
    }

    mod other {
        pub trait StorageConnector: Send {}
    }
}

mod drivers {
    pub trait Native<T>: Send + Sync {}
}

fn main() {}
