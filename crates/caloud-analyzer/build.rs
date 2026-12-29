//! Info: (20261229 - Luphia) M9-43：由分析器原始碼算出修訂指紋（`CALOUD_ANALYZER_REVISION`）。
//! 解析規則一有改動指紋就不同，舊解析會在下次部署前自動重新解析，不必靠人記得遞增版本號。
use std::path::{Path, PathBuf};

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") && p.file_name().is_some_and(|n| n != "tests.rs") {
            out.push(p);
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=build.rs");
    let mut files = vec![];
    collect(Path::new("src"), &mut files);
    files.sort();
    // Info: (20261229 - Luphia) FNV-1a 64：不依賴 std 雜湊的實作細節，同一份原始碼在任何工具鏈得到相同指紋
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for b in bytes {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for f in &files {
        feed(f.to_string_lossy().replace('\\', "/").as_bytes());
        // Info: (20261229 - Luphia) 換行正規化：Windows checkout 不影響指紋
        let text = std::fs::read(f).unwrap_or_default();
        let text: Vec<u8> = text.into_iter().filter(|b| *b != b'\r').collect();
        feed(&text);
    }
    println!("cargo:rustc-env=CALOUD_ANALYZER_REVISION={h:016x}");
}
