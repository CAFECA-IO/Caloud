// Info: (20270101 - Luphia) FR-ENV-06 Embed the reader built in the trusted build stage.
// Development builds without that input advertise no live MDBX capability.
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=CALOUD_MDBX_LIB");
    println!("cargo:rerun-if-changed=src/transfer/borg.c");
    let reader = env::var_os("CALOUD_MDBX_LIB")
        .map(PathBuf::from)
        .map(|path| {
            println!("cargo:rerun-if-changed={}", path.display());
            let data = fs::read(path).expect("FR-ENV-06: missing bundled MDBX reader");
            assert!((64..=4 << 20).contains(&data.len()) && data.starts_with(b"\x7fELF\x02\x01"));
            assert_eq!(u16::from_le_bytes([data[16], data[17]]), 3);
            if env::var("CARGO_CFG_TARGET_OS").unwrap() == "linux" {
                let machine = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
                    "x86_64" => 62,
                    "aarch64" => 183,
                    _ => panic!("unsupported MDBX reader architecture"),
                };
                assert_eq!(u16::from_le_bytes([data[18], data[19]]), machine);
            }
            data
        })
        .unwrap_or_default();
    fs::write(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("reader.so"), reader).unwrap();
}
