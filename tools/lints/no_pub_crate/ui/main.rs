#![allow(dead_code)]

pub(crate) fn crate_visible() {}
pub(in crate) fn explicit_root() {}

mod drivers {
    pub(in /* scope */ crate::drivers) mod blocking_storage {}
    pub fn public() {}
    fn private() {}
}

fn main() {}
