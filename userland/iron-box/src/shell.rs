#![no_std]
#![no_main]

iron_rt::entry!(main);

fn main() -> i32 {
    iron_box::sh::main()
}
