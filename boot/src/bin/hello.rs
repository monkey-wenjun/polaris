#![no_std]
#![no_main]
use core::fmt::Write;
use uefi::prelude::*;

#[entry]
fn main(_image: Handle, mut st: SystemTable<Boot>) -> Status {
    let _ = writeln!(st.stdout(), "HELLO FROM CHILD IMAGE");
    boot::stall(5_000_000);
    Status::SUCCESS
}
