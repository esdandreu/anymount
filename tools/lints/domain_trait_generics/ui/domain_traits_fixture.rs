#![allow(dead_code)]

mod domain {
    pub trait Driver<C> {}
    pub trait Capacity<const N: usize> {}

    pub trait Borrowing<'a> {
        type Entries<'b>: Iterator<Item = &'b str> where Self: 'b;
    }
    trait Private<T> {}
    pub struct Data<T>(T);
}

mod drivers {
    pub trait Native<T> {}
}

fn main() {}
