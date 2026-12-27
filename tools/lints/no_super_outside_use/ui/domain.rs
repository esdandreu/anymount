mod domain {
    pub trait Measure {
        const VALUE: usize;
    }

    pub struct Point {
        pub x: usize,
    }

    pub struct Pair(pub usize);
    pub const LIMIT: usize = 1;
}

mod domainish {
    pub const LIMIT: usize = 2;
}

mod consumer {
    pub use crate::domain::Pair;
    use crate::{domain::{Measure, Point, LIMIT}, domainish};

    struct Imported;
    impl Measure for Imported {
        const VALUE: usize = LIMIT;
    }

    struct Inline;
    impl crate::domain::Measure for Inline {
        const VALUE: usize = 0;
    }

    fn imported(point: Point) -> usize {
        let Point { x } = point;
        let Pair(y) = Pair(crate::domainish::LIMIT);
        x + y + domainish::LIMIT
    }

    fn inline(value: Pair) -> (crate /* gap */ :: domain :: Point, usize) {
        let crate::domain::Pair(x) = value;
        let x = x + crate::domain::LIMIT + <Inline as crate::domain::Measure>::VALUE;
        (crate::domain::Point { x }, x)
    }
}

fn main() {}
