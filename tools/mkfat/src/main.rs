extern crate alloc;

#[path = "../../../boot/src/fat16.rs"]
mod fat16;

use std::io::Write;

fn main() {
    let files = vec![
        (r"\EFI\BOOT\BOOTX64.EFI".to_string(), vec![0xABu8; 3000]),
        (r"\EFI\Microsoft\Boot\BCD".to_string(), b"BCD-TEST".to_vec()),
        (r"\boot\boot.sdi".to_string(), b"SDI-TEST".to_vec()),
        (r"\sources\boot.wim".to_string(), (0..700000u32).map(|i| (i % 251) as u8).collect()),
    ];
    let img = fat16::Fat16::build(&files, 0x1234_5678).expect("build");
    let out = std::env::args().nth(1).unwrap_or_else(|| "/tmp/test-fat.img".into());
    let mut f = std::fs::File::create(&out).unwrap();
    let mut sector = vec![0u8; 512];
    for lba in 0..img.total_sectors {
        let n = img.read(lba, 512, sector.as_mut_ptr());
        f.write_all(&sector[..n.max(0)]).unwrap();
        if n == 0 { break; }
    }
    println!("wrote {out}, {} sectors", img.total_sectors);
}
