//! Info: (20261219 - Luphia) 驗證計畫（M6，[ADR 0020](../../docs/adr/0020-verification.md)）：專案測試、lint 指令與煙霧測試路徑。
//!
//! Info: (20261219 - Luphia) 依語言偵測（Node `scripts.test`／`scripts.lint`、`cargo test`、`go test ./...`、`pytest`），
//! Info: (20261219 - Luphia) `.caloud/verify.yml` 可整個覆寫。
use crate::fs::RepoFs;
use crate::{Confidence, Ctx};
use serde::{Deserialize, Serialize};

/// Info: (20261219 - Luphia) 在 gVisor 測試沙箱中執行的指令
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyCmd {
    pub image: String,
    #[serde(default)]
    pub setup: String,
    pub command: String,
}

/// Info: (20261219 - Luphia) 發布前任務（FR-ENV-08，ADR 0021）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseTask {
    pub service: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VerifyPlan {
    /// Info: (20261219 - Luphia) 發布前任務（驗證與部署都執行）
    #[serde(default)]
    pub release: Vec<ReleaseTask>,
    #[serde(default)]
    pub test: Option<VerifyCmd>,
    #[serde(default)]
    pub lint: Option<VerifyCmd>,
    /// Info: (20261219 - Luphia) 煙霧測試的路徑（至少 `/`）
    #[serde(default)]
    pub smoke: Vec<String>,
    /// Info: (20261219 - Luphia) 來自 `.caloud/verify.yml`
    #[serde(default)]
    pub custom: bool,
}

/// Info: (20261219 - Luphia) `.caloud/verify.yml` 的格式；`lint` 的 image、setup 省略時沿用 `test`
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileCmd {
    image: Option<String>,
    setup: Option<String>,
    command: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifyFile {
    release: Option<Vec<ReleaseTask>>,
    test: Option<FileCmd>,
    lint: Option<FileCmd>,
    smoke: Option<Vec<String>>,
}

pub const VERIFY_FILE: &str = ".caloud/verify.yml";

/// Info: (20261219 - Luphia) npm init 產生的預設 test 指令不算測試
fn placeholder(script: &str) -> bool {
    script.contains("no test specified")
}

fn valid_path(p: &str) -> bool {
    p.starts_with('/') && p.len() <= 200 && !p.contains(char::is_whitespace) && !p.contains("://")
}

fn valid_image(s: &str) -> bool {
    !s.is_empty() && s.len() <= 200 && s.chars().all(|c| c.is_ascii_alphanumeric() || "/:.-_@".contains(c))
}

/// Info: (20261219 - Luphia) 依語言偵測
fn detect(fs: &RepoFs) -> VerifyPlan {
    let mut plan = VerifyPlan {
        smoke: vec!["/".into()],
        ..Default::default()
    };
    if let Some(text) = fs.read("package.json") {
        let pkg: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        let script = |k: &str| pkg["scripts"][k].as_str().map(str::to_string);
        let node_v = pkg["engines"]["node"]
            .as_str()
            .and_then(crate::templates::major)
            .or_else(|| fs.read(".nvmrc").as_deref().and_then(crate::templates::major))
            .filter(|v| (18..=30).contains(v))
            .unwrap_or(22);
        let (setup, run) = if fs.is_file("pnpm-lock.yaml") {
            ("corepack enable && pnpm install --frozen-lockfile", "pnpm")
        } else if fs.is_file("yarn.lock") {
            ("corepack enable && yarn install --frozen-lockfile", "yarn")
        } else if fs.is_file("package-lock.json") {
            ("npm ci", "npm run")
        } else {
            ("npm install", "npm run")
        };
        let cmd = |name: &str| VerifyCmd {
            image: format!("node:{node_v}-bookworm"),
            setup: setup.into(),
            command: format!("{run} {name}"),
        };
        if script("test").is_some_and(|t| !placeholder(&t)) {
            plan.test = Some(cmd("test"));
        }
        if script("lint").is_some() {
            plan.lint = Some(cmd("lint"));
        }
    } else if fs.is_file("Cargo.toml") {
        plan.test = Some(VerifyCmd {
            image: "rust:1-bookworm".into(),
            setup: String::new(),
            // Info: (20261227 - Luphia) FR-CI-12 由鎖檔決定指令，不在測試失敗時切換依賴。
            command: if fs.is_file("Cargo.lock") {
                "cargo test --locked"
            } else {
                "cargo test"
            }
            .into(),
        });
    } else if let Some(gomod) = fs.read("go.mod") {
        let v = gomod
            .lines()
            .find_map(|l| l.strip_prefix("go "))
            .map(|v| v.trim().split('.').take(2).collect::<Vec<_>>().join("."))
            .filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.'))
            .unwrap_or_else(|| "1".into());
        plan.test = Some(VerifyCmd {
            image: format!("golang:{v}-bookworm"),
            setup: String::new(),
            command: "go test ./...".into(),
        });
    } else {
        let deps = crate::templates::python_deps(fs);
        let has_pytest = deps.iter().any(|(n, _)| n == "pytest") || fs.is_file("pytest.ini") || fs.is_file("conftest.py");
        if has_pytest {
            let setup = if fs.is_file("requirements.txt") {
                "pip install -r requirements.txt pytest"
            } else {
                "pip install . pytest"
            };
            plan.test = Some(VerifyCmd {
                image: "python:3.12-bookworm".into(),
                setup: setup.into(),
                command: "pytest".into(),
            });
        }
    }
    plan
}

// Info: (20261226 - Luphia) FR-CI-10 設定錯誤須阻擋發布，不回退至推測指令。
pub(crate) fn invalid(cx: &mut Ctx, reason: &str) -> VerifyPlan {
    let msg = format!("{VERIFY_FILE}：{reason}");
    cx.errors.push(msg.clone());
    cx.note("verify_file", Confidence::Low, msg, vec![cx.ev(VERIFY_FILE, None)]);
    VerifyPlan::default()
}

pub(crate) fn plan(cx: &mut Ctx) -> VerifyPlan {
    if cx.fs.absent(VERIFY_FILE) {
        return detect(cx.fs);
    }
    let Some(text) = cx.fs.read(VERIFY_FILE) else {
        return invalid(cx, "無法讀取，請檢查大小、權限與符號連結");
    };
    let Ok(file) = serde_yaml::from_str::<VerifyFile>(&text) else {
        return invalid(cx, "格式或欄位錯誤");
    };
    if file.test.is_none() && file.lint.is_none() && file.smoke.is_none() && file.release.is_none() {
        return invalid(cx, "缺少驗證設定");
    }
    let ev = cx.ev(VERIFY_FILE, None);
    let detected = detect(cx.fs);
    let base = detected.test;
    let to_cmd = |c: FileCmd, fallback: Option<&VerifyCmd>| -> Option<VerifyCmd> {
        let image = c.image.or_else(|| fallback.map(|f| f.image.clone()))?;
        (valid_image(&image) && !c.command.trim().is_empty()).then(|| VerifyCmd {
            image,
            setup: c.setup.or_else(|| fallback.map(|f| f.setup.clone())).unwrap_or_default(),
            command: c.command,
        })
    };
    let required = (file.test.is_some(), file.lint.is_some());
    let test = file.test.and_then(|c| to_cmd(c, base.as_ref()));
    let lint = file
        .lint
        .and_then(|c| to_cmd(c, test.as_ref().or(base.as_ref()).or(detected.lint.as_ref())));
    if required != (test.is_some(), lint.is_some()) {
        return invalid(cx, "test 或 lint 的映像、指令無效");
    }
    let mut smoke = file.smoke.unwrap_or_default();
    if smoke.len() > 20 || smoke.iter().any(|p| !valid_path(p)) {
        return invalid(cx, "smoke 路徑無效或超過 20 筆");
    }
    if smoke.is_empty() {
        smoke.push("/".into());
    }
    cx.note(
        "verify_file",
        Confidence::High,
        format!("使用 `{VERIFY_FILE}` 的驗證設定。"),
        vec![ev],
    );
    VerifyPlan {
        release: file.release.unwrap_or_default(),
        test,
        lint,
        smoke,
        custom: true,
    }
}

/// Info: (20261219 - Luphia) 發布前任務（ADR 0021）：`verify.yml` 已指定時沿用；否則偵測帶 profiles 的 migrate／seed 服務與 Prisma migrations。
/// Info: (20261219 - Luphia) 只保留 compose 中存在的服務。
pub(crate) fn release(cx: &mut Ctx, plan: &mut VerifyPlan, doc: &serde_yaml::Value) {
    let Some(services) = doc.get("services").and_then(serde_yaml::Value::as_mapping) else {
        plan.release.clear();
        return;
    };
    let names: Vec<String> = services.keys().filter_map(|k| k.as_str().map(str::to_string)).collect();
    if plan.custom && !plan.release.is_empty() {
        let expected = plan.release.len();
        plan.release
            .retain(|r| names.contains(&r.service) && r.command.as_deref().is_none_or(|c| !c.trim().is_empty()));
        if plan.release.len() != expected {
            *plan = invalid(cx, "release 服務不存在或指令空白");
        }
        return;
    }
    let mut out = Vec::new();
    for (k, v) in services {
        let Some(name) = k.as_str() else { continue };
        if v.get("profiles").is_none() {
            continue;
        }
        let cmd = match v.get("command") {
            Some(serde_yaml::Value::String(c)) => c.clone(),
            Some(serde_yaml::Value::Sequence(l)) => l.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" "),
            _ => String::new(),
        };
        let hay = format!("{} {}", name.to_ascii_lowercase(), cmd.to_ascii_lowercase());
        if hay.contains("migrat") || hay.contains("seed") {
            out.push(ReleaseTask {
                service: name.to_string(),
                command: None,
            });
        }
    }
    if out.is_empty() && cx.fs.is_dir("prisma/migrations") {
        let app = services
            .iter()
            .find(|(_, v)| v.get("build").is_some() && v.get("profiles").is_none())
            .and_then(|(k, _)| k.as_str());
        if let Some(app) = app {
            out.push(ReleaseTask {
                service: app.to_string(),
                command: Some("npx prisma migrate deploy".into()),
            });
        }
    }
    if !out.is_empty() {
        let list: Vec<String> = out
            .iter()
            .map(|r| match &r.command {
                Some(c) => format!("`{}`（{c}）", r.service),
                None => format!("`{}`", r.service),
            })
            .collect();
        cx.note(
            "release",
            Confidence::Medium,
            format!("發布前任務：{}；驗證與部署時在啟動新版前執行，失敗則保留舊版。", list.join("、")),
            vec![],
        );
    }
    plan.release = out;
}
