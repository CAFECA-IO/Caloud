//! Info: (20270101 - Luphia) FR-ENV-06 讀取控制面獨有的備份復原鑰，錯誤不得夾帶輸入值或路徑。
use super::MasterKey;
use anyhow::{anyhow, ensure, Result};
use std::{env, path::Path};
use zeroize::Zeroizing;

const INVALID: &str = "復原鑰須為獨立的 32 bytes 標準 Base64，請核對設定與檔案權限";

fn optional(name: &str) -> Result<Zeroizing<String>> {
    match env::var(name) {
        Ok(value) => Ok(Zeroizing::new(value)),
        Err(env::VarError::NotPresent) => Ok(Zeroizing::default()),
        Err(_) => Err(anyhow!(INVALID)),
    }
}

pub(super) fn load() -> Result<Option<MasterKey>> {
    let inline = optional("CALOUD_BACKUP_KEY")?;
    let file = env::var_os("CALOUD_BACKUP_KEY_FILE");
    let master = optional("CALOUD_MASTER_KEY")?;
    parse(&inline, file.as_deref().map(Path::new), &master)
}

fn parse(inline: &str, path: Option<&Path>, master: &str) -> Result<Option<MasterKey>> {
    let file;
    let encoded = if let Some(path) = path {
        ensure!(inline.is_empty(), "復原鑰只能指定一種來源");
        file = read_private_file(path, 45).map_err(|_| anyhow!(INVALID))?;
        ensure!(file.len() == 44, INVALID);
        file.as_str()
    } else if inline.trim().is_empty() {
        return Ok(None);
    } else {
        inline.trim()
    };
    // Info: (20270101 - Luphia) FR-ENV-06 兩者使用相同的標準 Base64 解碼器，拒絕非標準尾端位元。
    ensure!(MasterKey::from_base64(master).is_ok() && encoded != master.trim(), INVALID);
    MasterKey::from_base64(encoded).map(Some).map_err(|_| anyhow!(INVALID))
}

#[cfg(unix)]
pub fn read_private_file(path: &Path, limit: usize) -> Result<Zeroizing<String>> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::{fs::File, io::Read, os::unix::fs::MetadataExt, path::Component};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let uid = rustix::process::geteuid().as_raw();
    let mut parts = path.components().peekable();
    ensure!(matches!(parts.next(), Some(Component::RootDir)), INVALID);
    let mut parent = open("/", flags | OFlags::DIRECTORY, Mode::empty())?;
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(anyhow!(INVALID));
        };
        if parts.peek().is_some() {
            parent = openat(&parent, name, flags | OFlags::DIRECTORY, Mode::empty())?;
            let meta = rustix::fs::fstat(&parent)?;
            ensure!(meta.st_uid == 0 || meta.st_uid == uid, INVALID);
            ensure!(meta.st_mode & 0o022 == 0 || meta.st_mode & 0o1000 != 0, INVALID);
            continue;
        }
        let f = File::from(openat(&parent, name, flags, Mode::empty())?);
        let meta = f.metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1 && (meta.uid() == 0 || meta.uid() == uid),
            INVALID
        );
        ensure!(
            matches!(meta.mode() & 0o7777, 0o400 | 0o600) && (1..=65536).contains(&limit) && meta.len() > 0 && meta.len() <= limit as u64,
            INVALID
        );
        let mut text = Zeroizing::new(String::with_capacity(limit + 1));
        f.take((limit + 1) as u64).read_to_string(&mut text)?;
        ensure!(text.len() as u64 == meta.len(), INVALID);
        if text.ends_with('\n') {
            text.pop();
        }
        return Ok(text);
    }
    Err(anyhow!(INVALID))
}

#[cfg(not(unix))]
pub fn read_private_file(_: &Path, _: usize) -> Result<Zeroizing<String>> {
    Err(anyhow!(INVALID))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
    };

    // Info: (20270101 - Luphia) FR-ENV-06 僅使用固定合成資料。檔案和上層目錄皆不得跟隨連結。
    #[test]
    fn only_private_canonical_files_are_accepted() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("caloud-synthetic-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let key = STANDARD.encode([7; 32]);
        let master = STANDARD.encode([8; 32]);
        let path = root.join("test-only-marker");
        let read = |file: &Path| parse("", Some(file), &master);
        assert!(read(&path).is_err());
        assert!(read(Path::new("relative")).is_err());
        assert!(read(&root).is_err());
        assert!(parse("", None, "").unwrap().is_none());
        assert!(parse(&key, None, &master).unwrap().is_some());
        assert!(parse(&key, None, &key).is_err());
        assert!(parse(&key, None, "").is_err());
        fs::write(&path, format!("{key}\n")).unwrap();
        for mode in [0o600, 0o400, 0o604, 0o660, 0o640, 0o700, 0o4600] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            // Info: (20270101 - Luphia) FR-ENV-06 部分檔案系統會自動清除 setuid，按實際權限查核。
            let actual = fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
            if mode != 0o4600 {
                assert_eq!(actual, mode);
            }
            assert_eq!(read(&path).is_ok(), matches!(actual, 0o600 | 0o400));
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(parse(&key, Some(&path), &master).is_err());
        assert!(parse("", Some(&path), &key).is_err());
        symlink(&path, root.join("link")).unwrap();
        symlink(&root, root.join("parent")).unwrap();
        assert!(read(&root.join("link")).is_err());
        assert!(read(&root.join("parent/test-only-marker")).is_err());
        fs::hard_link(&path, root.join("hard")).unwrap();
        assert!(read(&path).is_err());
        fs::remove_file(root.join("hard")).unwrap();
        fs::write(&path, &key).unwrap();
        assert!(read(&path).unwrap().is_some());
        for bad in [
            String::new(),
            format!("{key}\n\n"),
            "X".repeat(44),
            format!("{key} "),
            key.repeat(100),
        ] {
            fs::write(&path, &bad).unwrap();
            let error = read(&path).unwrap_err().to_string();
            assert!(!error.contains("test-only-marker") && !error.contains(&key));
        }
        fs::remove_dir_all(root).unwrap();
    }
}
