use super::*;
use caloud_orchestrator::{validate_with, Policy};
use std::path::PathBuf;

/// Info: (20261219 - Luphia) 在暫存目錄建出迷你儲存庫
struct Repo(PathBuf);

impl Repo {
    fn new(name: &str, files: &[(&str, &str)]) -> Self {
        let dir = std::env::temp_dir().join(format!("caloud-an-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (f, body) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        Repo(dir)
    }
    fn analyze(&self, root: &str) -> Analysis {
        let a = analyze(&self.0, &Options { root: root.into() });
        // Info: (20261219 - Luphia) 產出的 compose 一定通過平臺政策（FR-AN-02）
        if let Some(c) = &a.compose {
            let depth = a.compose_dir.split('/').filter(|s| !s.is_empty()).count();
            validate_with(c, Policy::platform(depth)).unwrap_or_else(|e| panic!("{e}\n{c}"));
        }
        a
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn has(a: &Analysis, key: &str) -> bool {
    a.findings.iter().any(|f| f.key == key)
}

fn public(a: &Analysis) -> &ServiceInfo {
    a.services.iter().find(|s| s.public).expect("public service")
}

fn env(a: &Analysis, name: &str) -> Provider {
    a.env
        .iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("env {name}"))
        .provider
}

/// Info: (20261219 - Luphia) 實測：`CALOUD_ANALYZER_REPOS=<dir>` 指向含多個儲存庫的目錄，印出解析結果（不進 CI）
#[test]
#[ignore]
fn print_real_repos() {
    let Ok(dir) = std::env::var("CALOUD_ANALYZER_REPOS") else { return };
    let roots: Vec<(String, String)> = std::env::var("CALOUD_ANALYZER_ROOTS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| p.split_once('=').map(|(a, b)| (a.to_string(), b.to_string())))
        .collect();
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    names.sort();
    for n in names {
        let mut runs = vec![String::new()];
        runs.extend(roots.iter().filter(|(r, _)| *r == n).map(|(_, root)| root.clone()));
        for root in runs {
            let a = analyze(&PathBuf::from(&dir).join(&n), &Options { root: root.clone() });
            if let Ok(out) = std::env::var("CALOUD_ANALYZER_JSON") {
                let f = PathBuf::from(out).join(format!(
                    "{n}{}.json",
                    if root.is_empty() { String::new() } else { format!("-{root}") }
                ));
                std::fs::write(f, serde_json::to_string_pretty(&a).unwrap()).unwrap();
            }
            println!("===== {n} (root={root:?})");
            println!(
                "source: {:?}  compose_dir: {:?}  confirm: {}",
                a.source, a.compose_dir, a.needs_confirmation
            );
            for s in &a.services {
                println!("  svc {:<14} {:?} port={:?} public={}", s.name, s.role, s.port, s.public);
            }
            for f in &a.findings {
                let ev: Vec<String> = f.evidence.iter().map(|e| format!("{}:{}", e.file, e.line.unwrap_or(0))).collect();
                println!("  [{:?}] {} — {} {:?}", f.confidence, f.key, f.message, ev);
            }
            for e in &a.errors {
                println!("  ERROR {e}");
            }
            let user: Vec<&str> = a
                .env
                .iter()
                .filter(|e| e.provider == Provider::User)
                .map(|e| e.name.as_str())
                .collect();
            let plat: Vec<&str> = a
                .env
                .iter()
                .filter(|e| e.provider != Provider::User)
                .map(|e| e.name.as_str())
                .collect();
            println!("  env platform/generated: {plat:?}");
            println!("  env user ({}): {:?}", user.len(), &user[..user.len().min(15)]);
            if let Some(c) = &a.compose {
                println!("--- compose\n{c}");
            }
        }
    }
}

// Info: (20261219 - Luphia) FR-AN-03：`.caloud/compose.yml` 優先，原樣使用（仍須通過平臺政策）
#[test]
fn override_compose_wins() {
    let r = Repo::new(
        "override",
        &[
            (".caloud/compose.yml", "services:\n  api:\n    build: .\n    expose: ['9000']\n"),
            ("docker-compose.yml", "services:\n  other:\n    image: nginx\n"),
            ("package.json", "{}"),
        ],
    );
    let a = r.analyze("");
    assert_eq!(
        a.source,
        Source::Override {
            file: ".caloud/compose.yml".into()
        }
    );
    assert!(a.errors.is_empty(), "{:?}", a.errors);
    let p = public(&a);
    assert_eq!((p.name.as_str(), p.port), ("api", Some(9000)));
    assert!(!a.compose.unwrap().contains("other"));

    // Info: (20261219 - Luphia) 覆寫檔也不能繞過政策
    let bad = Repo::new(
        "override-bad",
        &[(".caloud/compose.yml", "services:\n  a:\n    build: .\n    network_mode: host\n")],
    );
    let a = bad.analyze("");
    assert!(a.compose.is_none());
    assert!(!a.errors.is_empty());
    assert!(a.needs_confirmation);
}

// Info: (20261219 - Luphia) FR-AN-01、FR-AN-02：沿用 compose；ports、container_name 移除，相對路徑掛載改具名 volume
#[test]
fn compose_is_normalized_for_platform() {
    let compose = "version: '3.8'\nservices:\n  web:\n    build: .\n    container_name: my_web\n    ports: ['8080:3000']\n    env_file: .env\n    volumes: ['./uploads:/app/uploads']\n  cache:\n    image: redis:7\n";
    let r = Repo::new(
        "compose",
        &[("docker-compose.yml", compose), ("Dockerfile", "FROM node\nEXPOSE 3000\n")],
    );
    let a = r.analyze("");
    assert_eq!(
        a.source,
        Source::Compose {
            file: "docker-compose.yml".into()
        }
    );
    let c = a.compose.clone().unwrap();
    for gone in ["container_name", "ports", "env_file", "version", "./uploads"] {
        assert!(!c.contains(gone), "{gone} still in\n{c}");
    }
    assert!(c.contains("web-uploads:/app/uploads"));
    let web = a.services.iter().find(|s| s.name == "web").unwrap();
    assert_eq!((web.role, web.port, web.public), (Role::App, Some(3000), true));
    assert_eq!(a.services.iter().find(|s| s.name == "cache").unwrap().role, Role::Cache);
    for k in ["ports_removed", "container_name_removed", "bind_to_volume", "env_file"] {
        assert!(has(&a, k), "missing {k}");
    }
    // Info: (20261219 - Luphia) 依據含行號（FR-AN-04）
    let f = a.findings.iter().find(|f| f.key == "container_name_removed").unwrap();
    assert_eq!(
        f.evidence[0],
        Evidence {
            file: "docker-compose.yml".into(),
            line: Some(5)
        }
    );
}

// Info: (20261219 - Luphia) FR-AN-05：docker.sock 等違反政策者列為阻擋項，不產出 compose
#[test]
fn policy_violations_become_errors() {
    let compose = "services:\n  web:\n    build: .\n  worker:\n    build: .\n    volumes: ['/var/run/docker.sock:/var/run/docker.sock']\n";
    let r = Repo::new("dockersock", &[("docker-compose.yml", compose)]);
    let a = r.analyze("");
    assert!(a.compose.is_none());
    assert!(a.errors[0].contains("worker"), "{:?}", a.errors);
    assert!(a.needs_confirmation);
    assert_eq!(a.services.len(), 2, "仍列出服務供確認頁顯示");
}

// Info: (20261219 - Luphia) ADR 0014：compose 只有附加服務時與範本合併
#[test]
fn auxiliary_compose_merges_with_template() {
    let compose = "services:\n  postgres:\n    image: postgres:16\n    ports: ['5435:5432']\n";
    let pkg =
        r#"{"scripts":{"build":"prisma generate && next build","start":"next start"},"dependencies":{"next":"15","@prisma/client":"6"}}"#;
    let schema = "datasource db {\n  provider = \"postgresql\"\n  url      = env(\"DATABASE_URL\")\n}\n";
    let r = Repo::new(
        "merge",
        &[
            ("docker-compose.yml", compose),
            ("package.json", pkg),
            ("package-lock.json", "{}"),
            ("prisma/schema.prisma", schema),
        ],
    );
    let a = r.analyze("");
    assert!(has(&a, "merge"));
    let c = a.compose.clone().unwrap();
    assert!(c.contains("dockerfile_inline"));
    assert!(!c.contains("db-data"), "已有 postgres，不重複加入");
    assert!(!c.contains("prisma generate\n"), "build 已含 prisma generate");
    assert_eq!(public(&a).name, "web");
    assert_eq!(a.services.iter().find(|s| s.name == "postgres").unwrap().role, Role::Database);
    let db = a.findings.iter().find(|f| f.key == "database").unwrap();
    assert_eq!(db.confidence, Confidence::Medium);
    assert_eq!(
        db.evidence[0],
        Evidence {
            file: "prisma/schema.prisma".into(),
            line: Some(2)
        }
    );
}

// Info: (20261219 - Luphia) FR-AN-01：Node 範本、Next 的 -p、Prisma 判斷 PostgreSQL 並注入連線字串
#[test]
fn node_template_with_database() {
    let pkg = "{\n  \"scripts\": {\n    \"build\": \"next build\",\n    \"start\": \"next start -p 10002\"\n  },\n  \"engines\": {\"node\": \">=20\"},\n  \"dependencies\": {\"next\": \"15\", \"@prisma/client\": \"6\", \"ioredis\": \"5\"}\n}\n";
    let schema = "datasource db {\n  provider = \"postgresql\"\n  url = env(\"PG_URL\")\n}\n";
    let src = "const k = process.env.STRIPE_KEY;\nconst u = process.env['PG_URL'];\nconst p = process.env.PORT;\n";
    let r = Repo::new(
        "node",
        &[
            ("package.json", pkg),
            ("pnpm-lock.yaml", ""),
            ("prisma/schema.prisma", schema),
            ("src/a.ts", src),
            (".env.example", "# x\nSTRIPE_KEY=\nexport OTHER=1\n"),
        ],
    );
    let a = r.analyze("");
    assert_eq!(
        a.source,
        Source::Template {
            template: "node/next".into()
        }
    );
    let c = a.compose.clone().unwrap();
    assert!(c.contains("FROM node:20-bookworm-slim"));
    assert!(c.contains("pnpm install --frozen-lockfile"));
    assert!(c.contains("RUN npx prisma generate"));
    assert!(c.contains("PG_URL: postgres://app:${CALOUD_DB_PASSWORD}@db:5432/app"), "{c}");
    assert!(c.contains("REDIS_URL: redis://redis:6379"));
    assert!(c.contains("db-data"));
    assert_eq!(public(&a).port, Some(10002));
    let port = a.findings.iter().find(|f| f.key == "port").unwrap();
    assert_eq!(port.evidence[0].line, Some(4));
    assert_eq!(env(&a, "PG_URL"), Provider::Platform);
    assert_eq!(env(&a, "REDIS_URL"), Provider::Platform);
    assert_eq!(env(&a, "PORT"), Provider::Platform);
    assert_eq!(env(&a, "STRIPE_KEY"), Provider::User);
    assert_eq!(env(&a, "OTHER"), Provider::User);
    assert!(!a.env.iter().any(|e| e.name.ends_with("_ONLY")), "測試檔的變數不列入");
    assert_eq!(env(&a, "CALOUD_DB_PASSWORD"), Provider::Generated);
    let stripe = a.env.iter().find(|e| e.name == "STRIPE_KEY").unwrap();
    assert!(stripe.evidence.contains(&Evidence {
        file: "src/a.ts".into(),
        line: Some(1)
    }));
    assert!(!a.needs_confirmation);
}

// Info: (20261219 - Luphia) FR-AN-01：Rust、Go、Python、靜態網站範本
#[test]
fn other_language_templates() {
    let rust = Repo::new(
        "rust",
        &[(
            "Cargo.toml",
            "[package]\nname = \"svc\"\n\n[dependencies]\nsqlx = { version = \"0.8\", features = [\"postgres\"] }\n",
        )],
    );
    let a = rust.analyze("");
    assert_eq!(a.source, Source::Template { template: "rust".into() });
    let c = a.compose.clone().unwrap();
    assert!(c.contains("--bin svc") && c.contains("DATABASE_URL"));
    assert_eq!(public(&a).port, Some(8080));

    let go = Repo::new(
        "go",
        &[
            ("go.mod", "module x\n\ngo 1.22.3\n\nrequire github.com/redis/go-redis/v9 v9.0.0\n"),
            ("cmd/server/main.go", "package main\nfunc main(){}\n"),
            ("lib/a.go", "package lib\nimport \"os\"\nvar _ = os.Getenv(\"API_TOKEN\")\n"),
        ],
    );
    let a = go.analyze("");
    let c = a.compose.clone().unwrap();
    assert!(c.contains("golang:1.22") && c.contains("./cmd/server") && c.contains("REDIS_URL"));
    assert_eq!(env(&a, "API_TOKEN"), Provider::User);

    let py = Repo::new(
        "py",
        &[
            ("requirements.txt", "fastapi>=0.110\npsycopg[binary]\n"),
            ("app/main.py", "from fastapi import FastAPI\napi = FastAPI()\n"),
        ],
    );
    let a = py.analyze("");
    assert_eq!(
        a.source,
        Source::Template {
            template: "python/fastapi".into()
        }
    );
    let c = a.compose.clone().unwrap();
    assert!(c.contains("uvicorn\", \"app.main:api\""), "{c}");
    assert!(c.contains("pip install --no-cache-dir uvicorn"), "依賴沒有 uvicorn 時另外安裝");
    assert!(c.contains("DATABASE_URL"));

    let site = Repo::new("static", &[("index.html", "<h1>hi</h1>")]);
    let a = site.analyze("");
    assert_eq!(a.source, Source::Static);
    assert_eq!(public(&a).port, Some(80));
}

// Info: (20261219 - Luphia) FR-AN-04：多個可能的進入點時為低信心，需要確認
#[test]
fn ambiguous_entrypoints_need_confirmation() {
    let py = Repo::new(
        "py-multi",
        &[
            ("requirements.txt", "fastapi\nuvicorn\n"),
            ("svc/a.py", "app = FastAPI()\n"),
            ("svc/main.py", "app = FastAPI()\n"),
        ],
    );
    let a = py.analyze("");
    assert!(a.needs_confirmation);
    assert!(a.compose.unwrap().contains("svc.main:app"), "main.py 優先");

    let df = Repo::new(
        "dockerfile-noexpose",
        &[("Dockerfile", "FROM alpine\n"), ("Dockerfile.worker", "FROM alpine\nEXPOSE 9000\n")],
    );
    let a = df.analyze("");
    assert_eq!(
        a.source,
        Source::Dockerfile {
            files: vec!["Dockerfile".into(), "Dockerfile.worker".into()]
        }
    );
    assert!(a.needs_confirmation, "web 沒有 EXPOSE");
    assert_eq!(
        a.services.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        vec!["web", "worker"]
    );
}

// Info: (20261219 - Luphia) FR-AN-06：子目錄根目錄；根目錄沒有可解析檔案時建議子目錄
#[test]
fn subdirectory_root_and_suggestion() {
    let pkg = r#"{"scripts":{"start":"node server.js"},"dependencies":{"express":"4"}}"#;
    let r = Repo::new(
        "mono",
        &[("app/package.json", pkg), ("app/package-lock.json", "{}"), ("README.md", "x")],
    );
    let a = r.analyze("");
    assert!(a.compose.is_none());
    assert!(has(&a, "suggest_root"));
    assert_eq!(a.findings[0].evidence[0].file, "app/package.json");

    let a = r.analyze("app");
    assert_eq!(a.root, "app");
    assert_eq!(a.compose_dir, "app");
    assert_eq!(
        a.source,
        Source::Template {
            template: "node/express".into()
        }
    );
    assert!(a.compose.unwrap().contains("CMD [\"npm\", \"run\", \"start\"]"));

    let a = r.analyze("../etc");
    assert!(!a.errors.is_empty());
    let a = r.analyze("nope");
    assert!(!a.errors.is_empty());
}

// Info: (20261219 - Luphia) ADR 0014：compose 在子目錄時，範本的 build context 指回根目錄
#[test]
fn compose_in_subdir_uses_relative_context() {
    let r = Repo::new(
        "subcompose",
        &[
            ("docker/docker-compose.yml", "services:\n  redis:\n    image: redis:7\n"),
            ("go.mod", "module x\ngo 1.23\n"),
            ("main.go", "package main\n"),
        ],
    );
    let a = r.analyze("");
    assert_eq!(a.compose_dir, "docker");
    let c = a.compose.clone().unwrap();
    assert!(c.contains("context: .."), "{c}");
    assert_eq!(
        a.findings.iter().find(|f| f.key == "source").unwrap().confidence,
        Confidence::Medium
    );
}

// Info: (20261219 - Luphia) docs/07：解析不跟隨 symlink
#[cfg(unix)]
#[test]
fn symlinked_manifests_are_ignored() {
    let outside = Repo::new("outside", &[("package.json", r#"{"dependencies":{"next":"15"}}"#)]);
    let r = Repo::new("symlink", &[("README.md", "x")]);
    std::os::unix::fs::symlink(outside.0.join("package.json"), r.0.join("package.json")).unwrap();
    let a = r.analyze("");
    assert_eq!(a.source, Source::None);
    assert!(a.compose.is_none());
}

// Info: (20261219 - Luphia) Analysis 可序列化（之後存入 analyses 表）
#[test]
fn analysis_round_trips_as_json() {
    let r = Repo::new("json", &[("index.html", "x")]);
    let a = r.analyze("");
    let j = serde_json::to_value(&a).unwrap();
    assert_eq!(j["source"]["kind"], "static");
    assert_eq!(j["findings"][0]["confidence"], "high");
    let back: Analysis = serde_json::from_value(j).unwrap();
    assert_eq!(back.source, Source::Static);
}

fn finding<'a>(a: &'a Analysis, key: &str, contains: &str) -> &'a Finding {
    a.findings
        .iter()
        .find(|f| f.key == key && f.message.contains(contains))
        .unwrap_or_else(|| panic!("finding {key} ~ {contains}: {:#?}", a.findings))
}

// Info: (20261219 - Luphia) FR-AN-08：Node 原生模組與系統套件由範本加裝；預編譯者不加裝
#[test]
fn node_system_packages_are_installed() {
    let pkg = r#"{"scripts":{"start":"node server.js"},"dependencies":{"express":"4","canvas":"2","bcrypt":"5","playwright":"1","sharp":"0.33","fluent-ffmpeg":"2"}}"#;
    let r = Repo::new("node-sys", &[("package.json", pkg), ("package-lock.json", "{}")]);
    let a = r.analyze("");
    let c = a.compose.clone().unwrap();
    assert!(c.contains("apt-get install -y --no-install-recommends"), "{c}");
    for p in ["libcairo2-dev", "build-essential", "ffmpeg", "python3", "make", "g++"] {
        assert!(c.contains(p), "{p}\n{c}");
    }
    // Info: (20261219 - Luphia) apt 在安裝依賴之前；Playwright 在安裝依賴之後
    let apt = c.find("apt-get install").unwrap();
    let npm = c.find("RUN npm ci").unwrap();
    let pw = c.find("npx playwright install --with-deps chromium").unwrap();
    assert!(apt < npm && npm < pw, "{c}");
    let f = finding(&a, "system_package", "`canvas`");
    assert_eq!(f.confidence, Confidence::High);
    assert_eq!(f.evidence[0].file, "package.json");
    assert_eq!(finding(&a, "native_module", "`bcrypt`").confidence, Confidence::High);
    assert_eq!(finding(&a, "native_module", "`sharp`").confidence, Confidence::High);
    assert!(!c.contains("libvips"));
}

// Info: (20261219 - Luphia) FR-AN-08：Python、Go、Rust 與 Aptfile
#[test]
fn other_language_system_packages() {
    let py = Repo::new(
        "py-sys",
        &[
            ("requirements.txt", "fastapi\nopencv-python==4.9\npsycopg2\nplaywright\n"),
            ("main.py", "from fastapi import FastAPI\napp = FastAPI()\n"),
            ("Aptfile", "# extra\nimagemagick\nhttps://example.com/x.deb\nfoo; rm -rf /\n"),
        ],
    );
    let a = py.analyze("");
    let c = a.compose.clone().unwrap();
    for p in ["libgl1", "libglib2.0-0", "libpq-dev", "gcc", "imagemagick"] {
        assert!(c.contains(p), "{p}\n{c}");
    }
    assert!(!c.contains("example.com") && !c.contains("foo;"), "Aptfile 只接受套件名稱\n{c}");
    assert!(c.contains("RUN playwright install --with-deps chromium"));
    assert_eq!(finding(&a, "system_package", "Aptfile").confidence, Confidence::Medium);
    assert_eq!(finding(&a, "system_package", "不是套件名稱").confidence, Confidence::Medium);

    let go = Repo::new(
        "go-sys",
        &[
            ("go.mod", "module x\n\ngo 1.23\n\nrequire github.com/mattn/go-sqlite3 v1.14.0\n"),
            ("main.go", "package main\nfunc main() {}\n"),
        ],
    );
    let a = go.analyze("");
    let c = a.compose.clone().unwrap();
    assert!(c.contains("CGO_ENABLED=1") && c.contains("FROM debian:bookworm-slim"), "{c}");
    assert!(!c.contains("distroless"));
    finding(&a, "native_module", "cgo");

    let rust = Repo::new(
        "rust-sys",
        &[
            ("Cargo.toml", "[package]\nname = \"svc\"\n"),
            ("Cargo.lock", "[[package]]\nname = \"openssl-sys\"\nversion = \"0.9\"\n"),
        ],
    );
    let a = rust.analyze("");
    let c = a.compose.clone().unwrap();
    assert!(c.contains("ca-certificates libssl3"), "{c}");
    assert_eq!(finding(&a, "system_package", "openssl-sys").evidence[0].file, "Cargo.lock");
}

// Info: (20261219 - Luphia) FR-AN-07：寫入的目錄掛具名 volume；暫存、建置產物與含原始碼的目錄不掛
#[test]
fn persistent_dirs_get_named_volumes() {
    let pkg = r#"{"scripts":{"start":"node server.js"},"dependencies":{"express":"4","multer":"1"}}"#;
    let server = "const upload = multer({ dest: 'uploads/' });\n\
                  fs.writeFileSync('/tmp/x.txt', 'a');\n\
                  fs.mkdirSync('./dist/cache', { recursive: true });\n\
                  const dir = process.env.DATA_DIR || './data';\n\
                  fs.writeFileSync(`./reports/${id}.json`, 'a');\n\
                  fs.writeFileSync('src/gen.js', 'x');\n\
                  fs.writeFileSync('state.json', '{}');\n";
    let r = Repo::new(
        "persist",
        &[
            ("package.json", pkg),
            ("package-lock.json", "{}"),
            ("server.js", server),
            ("src/index.js", "module.exports = 1;\n"),
            ("media/.gitkeep", ""),
        ],
    );
    let a = r.analyze("");
    let c = a.compose.clone().unwrap();
    assert!(c.contains("web-uploads:/app/uploads"), "{c}");
    assert!(c.contains("web-data:/app/data"), "{c}");
    assert!(c.contains("web-media:/app/media"), "{c}");
    for no in ["/app/tmp", "/app/dist", "/app/src", "reports"] {
        assert!(!c.contains(no), "{no}\n{c}");
    }
    // Info: (20261219 - Luphia) 頂層宣告具名 volume
    let doc: serde_yaml::Value = serde_yaml::from_str(&c).unwrap();
    assert!(doc["volumes"].get("web-uploads").is_some());
    let up = finding(&a, "persistent_dir", "`uploads/`");
    assert_eq!(up.confidence, Confidence::High);
    assert_eq!(
        up.evidence[0],
        Evidence {
            file: "server.js".into(),
            line: Some(1)
        }
    );
    assert_eq!(finding(&a, "persistent_dir", "`data/`").confidence, Confidence::Medium);
    assert_eq!(finding(&a, "persistent_dir", "`src/`").confidence, Confidence::Medium);
    assert_eq!(finding(&a, "persistent_dir", "`state.json`").confidence, Confidence::Medium);
}

// Info: (20261219 - Luphia) FR-AN-07：Prisma SQLite 改指向 volume
#[test]
fn prisma_sqlite_moves_to_volume() {
    let pkg = r#"{"scripts":{"build":"next build"},"dependencies":{"next":"15","@prisma/client":"6"}}"#;
    let schema = "datasource db {\n  provider = \"sqlite\"\n  url = env(\"DATABASE_URL\")\n}\n";
    let r = Repo::new(
        "sqlite",
        &[("package.json", pkg), ("package-lock.json", "{}"), ("prisma/schema.prisma", schema)],
    );
    let a = r.analyze("");
    let c = a.compose.clone().unwrap();
    assert!(c.contains("DATABASE_URL: file:/app/data/app.db"), "{c}");
    assert!(c.contains("web-data:/app/data"), "{c}");
    assert_eq!(env(&a, "DATABASE_URL"), Provider::Platform);
    finding(&a, "persistent_dir", "Prisma 使用 SQLite");
}

// Info: (20261219 - Luphia) FR-AN-09：建置時變數以 build args 傳入，並標示隨環境不同者
#[test]
fn build_time_variables() {
    let pkg = r#"{"scripts":{"build":"next build"},"dependencies":{"next":"15"}}"#;
    let src =
        "const api = process.env.NEXT_PUBLIC_API_URL;\nconst ga = process.env.NEXT_PUBLIC_GA_ID;\nconst s = process.env.SECRET_KEY;\n";
    let r = Repo::new(
        "buildenv",
        &[("package.json", pkg), ("package-lock.json", "{}"), ("app/page.tsx", src)],
    );
    let a = r.analyze("");
    let c = a.compose.clone().unwrap();
    let arg = c.find("ARG NEXT_PUBLIC_API_URL").expect(&c);
    assert!(arg < c.find("RUN npm run build").unwrap(), "{c}");
    let doc: serde_yaml::Value = serde_yaml::from_str(&c).unwrap();
    assert_eq!(doc["services"]["web"]["build"]["args"]["NEXT_PUBLIC_GA_ID"], "${NEXT_PUBLIC_GA_ID}");
    assert!(!c.contains("ARG SECRET_KEY"));
    let get = |n: &str| a.env.iter().find(|e| e.name == n).unwrap();
    assert!(get("NEXT_PUBLIC_API_URL").build_time && get("NEXT_PUBLIC_API_URL").varies_by_env);
    assert!(get("NEXT_PUBLIC_GA_ID").build_time && !get("NEXT_PUBLIC_GA_ID").varies_by_env);
    assert!(!get("SECRET_KEY").build_time);
    assert_eq!(finding(&a, "build_env", "2 個建置時變數").confidence, Confidence::High);
    let v = finding(&a, "build_env", "staging 與 production");
    assert_eq!(v.confidence, Confidence::Medium);
    assert!(v.message.contains("NEXT_PUBLIC_API_URL") && !v.message.contains("GA_ID"));
    // Info: (20261219 - Luphia) 舊紀錄沒有新欄位仍可讀取
    let old: EnvVar = serde_json::from_str(r#"{"name":"X","provider":"user","evidence":[]}"#).unwrap();
    assert!(!old.build_time && !old.varies_by_env);
}

// Info: (20261219 - Luphia) FR-AN-07、FR-AN-08：用戶自己的 Dockerfile／compose 只檢查不修改
#[test]
fn existing_dockerfile_is_checked_not_modified() {
    let pkg = r#"{"dependencies":{"express":"4","fluent-ffmpeg":"2","bcrypt":"5"}}"#;
    let df = "FROM node:22-slim\nWORKDIR /srv\nRUN apt-get update && apt-get install -y build-essential\nCOPY . .\nEXPOSE 3000\n";
    let server = "fs.mkdirSync('uploads', { recursive: true });\nfs.writeFileSync('cache/x', 'a');\n";
    let compose = "services:\n  api:\n    build: .\n    volumes:\n      - cache-data:/srv/cache\nvolumes:\n  cache-data: {}\n";
    let r = Repo::new(
        "existing",
        &[
            ("package.json", pkg),
            ("Dockerfile", df),
            ("server.js", server),
            ("compose.yml", compose),
        ],
    );
    let a = r.analyze("");
    let c = a.compose.clone().unwrap();
    assert!(!c.contains("ffmpeg") && !c.contains("uploads"), "不修改用戶設定\n{c}");
    let f = finding(&a, "system_package", "`fluent-ffmpeg`");
    assert_eq!(f.confidence, Confidence::Medium);
    assert!(f.message.contains("`api`") && f.message.contains("Dockerfile"));
    assert!(!a.findings.iter().any(|f| f.message.contains("`bcrypt`")), "已安裝編譯工具");
    let p = finding(&a, "persistent_dir", "`uploads/`");
    assert!(p.message.contains("/srv/uploads"), "{}", p.message);
    // Info: (20261219 - Luphia) ADR 0024：附上可一鍵加上 volume 的位置
    assert_eq!(
        p.volume,
        Some(VolumeFix {
            service: "api".into(),
            target: "/srv/uploads".into()
        })
    );
    assert!(
        !a.findings
            .iter()
            .any(|f| f.key == "persistent_dir" && f.message.contains("`cache/`")),
        "已掛 volume"
    );
}

/// Info: (20261219 - Luphia) SwarmStorage 的 compose：IPFS 節點＋Next.js App（由範本產生）
const SWARM_COMPOSE: &str = "services:\n  ipfs_bootstrap:\n    image: ipfs/kubo:latest\n    container_name: ipfs_bootstrap\n    ports:\n      - \"5001:5001\"\n      - \"8080:8080\"\n    volumes:\n      - ipfs_data:/data/ipfs\nvolumes:\n  ipfs_data: {}\n";
const SWARM_PKG: &str =
    "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\" },\n  \"dependencies\": { \"next\": \"15\" }\n}\n";

// Info: (20261219 - Luphia) FR-AN-11：寫死的本機位址列為 High；FR-AN-07：`path.join(process.cwd(), 'room')`
#[test]
fn hardcoded_loopback_to_other_service() {
    let r = Repo::new(
        "swarm-old",
        &[
            ("docker-compose.yml", SWARM_COMPOSE),
            ("package.json", SWARM_PKG),
            (
                "src/app/api/v1/file/route.ts",
                "const IPFS_API_URL = 'http://127.0.0.1:5001';\nawait fetch(`${IPFS_API_URL}/api/v0/add`);\n",
            ),
            (
                "src/lib/room_store.ts",
                "const IPFS_API_URL = 'http://127.0.0.1:5001';\nconst ROOM_BASE_DIR = path.join(process.cwd(), 'room');\n",
            ),
            ("src/lib/self.ts", "const SELF = 'http://localhost:3000';\n"),
            ("src/lib/content.ts", "const C = path.join(process.cwd(), 'content');\n"),
            ("content/a.md", "# a\n"),
            ("tests/x.test.ts", "const T = 'http://127.0.0.1:5001';\n"),
        ],
    );
    let a = r.analyze("");
    let links: Vec<&Finding> = a.findings.iter().filter(|f| f.key == "service_link").collect();
    assert_eq!(links.len(), 1, "{links:#?}\n{:#?}\n{:?}", a.findings, a.compose);
    assert_eq!(links[0].confidence, Confidence::High);
    assert!(links[0].message.contains("http://ipfs_bootstrap:5001"), "{}", links[0].message);
    assert_eq!(links[0].evidence.len(), 2, "測試檔不算");
    let c = a.compose.unwrap();
    assert!(!c.contains("IPFS_API_URL"), "寫死時不填入");
    assert!(c.contains("/app/room"), "{c}");
    assert!(!c.contains("/app/content"), "已有內容的目錄是讀取");
}

// Info: (20261219 - Luphia) FR-AN-11：可由變數設定時自動填入服務名稱；FR-AN-07：`.drophere` 也掛 volume
#[test]
fn configurable_loopback_is_filled() {
    let r = Repo::new(
        "swarm-new",
        &[
            ("docker-compose.yml", SWARM_COMPOSE),
            ("package.json", SWARM_PKG),
            (
                "src/lib/server_env.ts",
                "export const IPFS_API_URL = (process.env.IPFS_API_URL?.trim() || 'http://127.0.0.1:5001').replace(/\\/+$/, '');\n\
                 export const ROOM_DATA_DIR = dirFromEnv(process.env.ROOM_DATA_DIR, path.join(process.cwd(), 'room'));\n\
                 export const DROPHERE_DATA_DIR = dirFromEnv(process.env.DROPHERE_DATA_DIR, path.join(process.cwd(), '.drophere'));\n\
                 const CONF = path.join(process.cwd(), '.env');\n",
            ),
        ],
    );
    let a = r.analyze("");
    let f = a.findings.iter().find(|f| f.key == "service_link").expect("service_link");
    assert_eq!(f.confidence, Confidence::Medium);
    assert!(f.message.contains("IPFS_API_URL=http://ipfs_bootstrap:5001"), "{}", f.message);
    assert_eq!(env(&a, "IPFS_API_URL"), Provider::Platform);
    let c = a.compose.unwrap();
    let doc: serde_yaml::Value = serde_yaml::from_str(&c).unwrap();
    let app = doc["services"]
        .as_mapping()
        .unwrap()
        .iter()
        .find(|(_, s)| s.get("build").is_some())
        .map(|(_, s)| s.clone())
        .unwrap();
    assert_eq!(app["environment"]["IPFS_API_URL"], "http://ipfs_bootstrap:5001", "{c}");
    let vols = serde_yaml::to_string(&app["volumes"]).unwrap();
    assert!(vols.contains("/app/room") && vols.contains("/app/.drophere"), "{vols}");
    assert!(!vols.contains(".env"));
    // Info: (20261219 - Luphia) ipfs 服務不被改動
    assert!(doc["services"]["ipfs_bootstrap"].get("environment").is_none());
}

// Info: (20261219 - Luphia) ADR 0020：依語言偵測測試與 lint 指令；npm 預設 placeholder 不算
#[test]
fn verify_plan_detection() {
    let r = Repo::new(
        "vp-node",
        &[
            (
                "package.json",
                "{\"scripts\":{\"start\":\"node a.js\",\"test\":\"vitest run\",\"lint\":\"eslint .\"},\"engines\":{\"node\":\">=20\"},\"dependencies\":{\"express\":\"4\"}}",
            ),
            ("pnpm-lock.yaml", ""),
        ],
    );
    let v = r.analyze("").verify;
    let t = v.test.unwrap();
    assert_eq!(t.image, "node:20-bookworm");
    assert_eq!(t.setup, "corepack enable && pnpm install --frozen-lockfile");
    assert_eq!(t.command, "pnpm test");
    assert_eq!(v.lint.unwrap().command, "pnpm lint");
    assert_eq!(v.smoke, ["/"]);

    let r = Repo::new(
        "vp-placeholder",
        &[(
            "package.json",
            "{\"scripts\":{\"start\":\"node a.js\",\"test\":\"echo \\\"Error: no test specified\\\" && exit 1\"}}",
        )],
    );
    assert!(r.analyze("").verify.test.is_none());

    let r = Repo::new(
        "vp-go",
        &[("go.mod", "module x\n\ngo 1.23.1\n"), ("main.go", "package main\nfunc main(){}\n")],
    );
    let t = r.analyze("").verify.test.unwrap();
    assert_eq!((t.image.as_str(), t.command.as_str()), ("golang:1.23-bookworm", "go test ./..."));
}

// Info: (20261219 - Luphia) ADR 0020：`.caloud/verify.yml` 覆寫；lint 沿用 test 的 image 與 setup
#[test]
fn verify_file_overrides() {
    let r = Repo::new(
        "vp-file",
        &[
            ("package.json", "{\"scripts\":{\"start\":\"node a.js\",\"test\":\"jest\"}}"),
            ("package-lock.json", "{}"),
            (
                ".caloud/verify.yml",
                "test:\n  command: npm run test:ci\nlint:\n  command: npm run lint\nsmoke: [/, /api/health]\n",
            ),
        ],
    );
    let a = r.analyze("");
    let v = a.verify;
    assert!(v.custom);
    let t = v.test.unwrap();
    assert_eq!((t.setup.as_str(), t.command.as_str()), ("npm ci", "npm run test:ci"));
    assert_eq!(v.lint.unwrap().image, t.image);
    assert_eq!(v.smoke, ["/", "/api/health"]);
    assert!(a
        .findings
        .iter()
        .any(|f| f.key == "verify_file" && f.confidence == Confidence::High));

    let r = Repo::new("vp-bad", &[("package.json", "{}"), (".caloud/verify.yml", "test: [\n")]);
    let a = r.analyze("");
    assert!(a.findings.iter().any(|f| f.key == "verify_file" && f.confidence == Confidence::Low));
}

// Info: (20261219 - Luphia) ADR 0021：發布前任務的偵測與 verify.yml
#[test]
fn release_tasks() {
    let compose = "services:\n  web:\n    build: .\n    expose: [3000]\n  migrate:\n    build: .\n    command: npx prisma migrate deploy\n    profiles: [tools]\n  tools:\n    image: busybox\n    profiles: [debug]\n";
    let r = Repo::new(
        "rel-compose",
        &[("docker-compose.yml", compose), ("Dockerfile", "FROM node:22\nEXPOSE 3000\n")],
    );
    let a = r.analyze("");
    assert_eq!(
        a.verify.release,
        vec![ReleaseTask {
            service: "migrate".into(),
            command: None
        }]
    );
    assert!(a.findings.iter().any(|f| f.key == "release"));

    let r = Repo::new(
        "rel-prisma",
        &[
            (
                "package.json",
                "{\"scripts\":{\"start\":\"next start\"},\"dependencies\":{\"next\":\"15\",\"@prisma/client\":\"6\"}}",
            ),
            (
                "prisma/schema.prisma",
                "datasource db {\n  provider = \"postgresql\"\n  url = env(\"DATABASE_URL\")\n}\n",
            ),
            ("prisma/migrations/0001_init/migration.sql", "CREATE TABLE a (id int);\n"),
        ],
    );
    let a = r.analyze("");
    assert_eq!(a.verify.release.len(), 1);
    assert_eq!(a.verify.release[0].command.as_deref(), Some("npx prisma migrate deploy"));

    let r = Repo::new(
        "rel-file",
        &[
            ("docker-compose.yml", compose),
            ("Dockerfile", "FROM node:22\nEXPOSE 3000\n"),
            (".caloud/verify.yml", "release:\n  - service: web\n    command: npm run seed\n"),
        ],
    );
    let a = r.analyze("");
    assert_eq!(
        a.verify.release,
        vec![ReleaseTask {
            service: "web".into(),
            command: Some("npm run seed".into())
        }],
        "保留有效任務"
    );
}

// Info: (20261219 - Luphia) FR-ENV-13（ADR 0022）：GPU 宣告與偵測
#[test]
fn gpu_detection() {
    // Info: (20261219 - Luphia) 用戶 compose 已宣告：保留並標記
    let compose = "services:\n  infer:\n    build: .\n    expose: [8000]\n    deploy: {resources: {reservations: {devices: [{driver: nvidia, count: 1, capabilities: [gpu]}]}}}\n";
    let r = Repo::new(
        "gpu-compose",
        &[
            ("docker-compose.yml", compose),
            ("Dockerfile", "FROM nvidia/cuda:12.4.1-runtime-ubuntu22.04\nEXPOSE 8000\n"),
        ],
    );
    let a = r.analyze("");
    assert!(a.errors.is_empty(), "{:?}", a.errors);
    assert!(a.services[0].gpu);
    assert!(a.compose.as_deref().unwrap().contains("capabilities"));
    assert!(a.findings.iter().any(|f| f.key == "gpu" && f.confidence == Confidence::High));

    // Info: (20261219 - Luphia) FR-ENV-21：x-caloud.gpu_memory 保留在 compose，並說明需求
    let declared = compose.replace(
        "capabilities: [gpu]}]}}}\n",
        "capabilities: [gpu]}]}}}\n    x-caloud: {gpu_memory: 12g}\n",
    );
    let r = Repo::new(
        "gpu-memory",
        &[
            ("docker-compose.yml", declared.as_str()),
            ("Dockerfile", "FROM nvidia/cuda:12.4.1-runtime-ubuntu22.04\nEXPOSE 8000\n"),
        ],
    );
    let a = r.analyze("");
    assert!(a.errors.is_empty(), "{:?}", a.errors);
    assert!(a.compose.as_deref().unwrap().contains("gpu_memory: 12g"), "{:?}", a.compose);
    assert!(
        a.findings.iter().any(|f| f.key == "gpu" && f.message.contains("12.0 GB")),
        "{:?}",
        a.findings
    );

    // Info: (20261219 - Luphia) 只有 Dockerfile：CUDA 基底映像 → 自動加上宣告，低信心待確認
    let r = Repo::new(
        "gpu-dockerfile",
        &[(
            "Dockerfile",
            "# syntax=docker/dockerfile:1\nFROM --platform=linux/amd64 pytorch/pytorch:2.5.1-cuda12.4-cudnn9-runtime\nEXPOSE 8000\n",
        )],
    );
    let a = r.analyze("");
    assert!(a.services[0].gpu, "{:?}", a.services);
    let f = a.findings.iter().find(|f| f.key == "gpu").unwrap();
    assert_eq!(f.confidence, Confidence::Low);
    assert_eq!(f.evidence[0].line, Some(2));
    assert!(a.needs_confirmation);
    assert!(a.compose.as_deref().unwrap().contains("gpu"));

    // Info: (20261219 - Luphia) 用戶 compose 沒宣告但有 GPU 依賴：只建議，不修改
    let r = Repo::new(
        "gpu-hint",
        &[
            ("docker-compose.yml", "services:\n  web:\n    build: .\n    expose: [3000]\n"),
            ("Dockerfile", "FROM node:22\nEXPOSE 3000\n"),
            (
                "package.json",
                "{\"scripts\":{\"start\":\"node a.js\"},\"dependencies\":{\"onnxruntime-node-gpu\":\"1\"}}",
            ),
        ],
    );
    let a = r.analyze("");
    assert!(!a.services[0].gpu);
    assert!(a.findings.iter().any(|f| f.key == "gpu" && f.confidence == Confidence::Medium));
    assert!(!a.compose.as_deref().unwrap().contains("capabilities"));

    // Info: (20261219 - Luphia) 一般映像不算
    for l in [
        "FROM node:22",
        "FROM tensorflow/tensorflow:2.17.0",
        "FROM pytorch/pytorch:2.5.1-cpu",
    ] {
        assert!(!crate::gpu::cuda_base(l), "{l}");
    }
    for l in [
        "FROM nvcr.io/nvidia/pytorch:24.10-py3",
        "from tensorflow/tensorflow:2.17.0-gpu AS base",
    ] {
        assert!(crate::gpu::cuda_base(l), "{l}");
    }
}

// Info: (20261219 - Luphia) FR-AN-12（ADR 0024）：呼叫形式只收字串字面量；有預設值者為選填，任一處沒有預設值即必填
#[test]
fn env_vars_required_and_optional() {
    let py = "import os\n\
def get(name):\n    return os.environ.get(name)\n\
A = os.getenv(\"API_KEY\")\n\
B = os.environ.get(\"LOG_LEVEL\", \"info\")\n\
C = os.getenv('TIMEOUT') or '30'\n\
D = os.environ[\"SECRET\"]\n";
    let js = "const a = process.env.MODE || 'dev';\nconst b = process.env['TOKEN'];\nconst c = process.env.MODE;\nconst d = process.env[key];\nconst e = process.env.REGION ?? 'tw';\n";
    let rs = "fn main() {\n let a = std::env::var(\"DATABASE_HOST\").unwrap_or_else(|_| \"x\".into());\n let b = env::var(\"API_SECRET\").expect(\"x\");\n let c = env::var(\"FLAG\").ok();\n let d = env::var(var_name);\n}\n";
    let go = "package main\nfunc main() {\n v, ok := os.LookupEnv(\"OPT_GO\")\n x := os.Getenv(\"REQ_GO\")\n}\n";
    let r = Repo::new(
        "env-optional",
        &[
            ("package.json", "{\"dependencies\":{\"express\":\"4\"}}"),
            ("server.js", js),
            ("tools/app.py", py),
            ("tools/main.rs", rs),
            ("tools/main.go", go),
        ],
    );
    let a = r.analyze("");
    let get = |n: &str| {
        a.env
            .iter()
            .find(|e| e.name == n)
            .unwrap_or_else(|| panic!("缺少 {n}: {:?}", a.env.iter().map(|e| &e.name).collect::<Vec<_>>()))
    };
    for n in ["name", "key", "var_name"] {
        assert!(!a.env.iter().any(|e| e.name == n), "`{n}` 是參數，不是變數名稱");
    }
    for n in ["API_KEY", "SECRET", "TOKEN", "MODE", "API_SECRET", "REQ_GO"] {
        assert!(!get(n).optional, "{n} 必填");
    }
    for n in ["LOG_LEVEL", "TIMEOUT", "REGION", "DATABASE_HOST", "FLAG", "OPT_GO"] {
        assert!(get(n).optional, "{n} 選填");
    }
}

// Info: (20261219 - Luphia) ADR 0024 補充（Unimatrix）：跨行方法鏈、Rust 包裝函式與 clap、Dockerfile ENV、只掃描建置的 crate
#[test]
fn env_vars_unimatrix_cases() {
    let config = "use std::path::PathBuf;\n\
fn var(name: &str) -> Option<String> {\n    std::env::var(name).ok().filter(|v| !v.is_empty())\n}\n\
pub fn load() -> anyhow::Result<Config> {\n\
    let bind: SocketAddr = var(\"UNIMATRIX_BIND\")\n        .unwrap_or_else(|| \"0.0.0.0:8080\".into())\n        .parse()\n        .context(\"UNIMATRIX_BIND\")?;\n\
    Ok(Config {\n        database_url: var(\"UNIMATRIX_DATABASE_URL\")\n            .or_else(|| var(\"DATABASE_URL\"))\n            .context(\"UNIMATRIX_DATABASE_URL is required\")?,\n\
        pdfium_lib: var(\"UNIMATRIX_PDFIUM_LIB\").map(PathBuf::from),\n    })\n}\n\
fn storage() -> anyhow::Result<S> {\n    let s = match var(\"STORE_ENDPOINT\") {\n        Some(endpoint) => S::S3 {\n            endpoint,\n            access_key: var(\"STORE_ACCESS_KEY\")\n                .context(\"required with an endpoint\")?,\n        },\n        None => S::Local,\n    };\n    Ok(s)\n}\n\
fn keys() -> anyhow::Result<()> {\n    let public = var(\"UNIMATRIX_PUB\")\n        .map(|k| parse(&k))\n        .transpose()?;\n    Ok(())\n}\n";
    let main = "fn main() {\n    if std::env::var(\"UNIMATRIX_LOG_FORMAT\").as_deref() == Ok(\"json\") {}\n\
    let port = std::env::var(\"UNIMATRIX_HEALTH\")\n        .ok()\n        .and_then(|b| b.parse::<u16>().ok());\n\
    let k = std::env::var(\"UNIMATRIX_KEY\")\n        .context(\"x\")?;\n}\n";
    let eval = "#[derive(clap::Subcommand)]\nenum Cmd {\n    Draft {\n        #[arg(long, env = \"UNIMATRIX_EVAL_ONLY\")]\n        pdfium_lib: PathBuf,\n    },\n}\n";
    let cli = "#[derive(clap::Parser)]\nstruct Cli {\n    #[arg(long, env = \"CLI_OPT\")]\n    /// doc\n    opt: Option<String>,\n    #[arg(long, env = \"CLI_REQ\")]\n    req: String,\n}\n";
    let dockerfile = "FROM rust:1 AS build\nENV BUILD_ONLY=1\nRUN cargo build --release --locked --bin unimatrix\nFROM debian:bookworm-slim AS base\nENV FROM_BASE=x\nFROM base\nENV UNIMATRIX_BIND=0.0.0.0:8080 \\\n    UNIMATRIX_PDFIUM_LIB=/usr/local/lib/libpdfium.so \\\n    UNIMATRIX_LOG_FORMAT=json\nCMD [\"unimatrix\"]\n";
    let r = Repo::new(
        "env-unimatrix",
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"server\", \"eval\", \"udm\"]\n[workspace.dependencies]\nudm = { path = \"udm\" }\n"),
            ("server/Cargo.toml", "[package]\nname = \"unimatrix-server\"\n[[bin]]\nname = \"unimatrix\"\npath = \"src/main.rs\"\n[dependencies]\nudm = { workspace = true }\n"),
            ("server/src/config.rs", config),
            ("server/src/main.rs", main),
            ("udm/Cargo.toml", "[package]\nname = \"udm\"\n"),
            ("udm/src/lib.rs", cli),
            ("eval/Cargo.toml", "[package]\nname = \"unimatrix-eval\"\n[dependencies]\nudm = { path = \"../udm\" }\n"),
            ("eval/src/main.rs", eval),
            (".env.example", "UNIMATRIX_CONSOLE_DIR=./console/out\n"),
            ("Dockerfile", dockerfile),
            ("docker-compose.yml", "services:\n  web:\n    build: .\n    ports: [\"8080:8080\"]\n"),
        ],
    );
    let a = r.analyze("");
    let get = |n: &str| {
        a.env
            .iter()
            .find(|e| e.name == n)
            .unwrap_or_else(|| panic!("缺少 {n}: {:?}", a.env.iter().map(|e| &e.name).collect::<Vec<_>>()))
    };
    for n in [
        "UNIMATRIX_BIND",
        "UNIMATRIX_PDFIUM_LIB",
        "UNIMATRIX_LOG_FORMAT",
        "UNIMATRIX_HEALTH",
        "UNIMATRIX_CONSOLE_DIR",
        "CLI_OPT",
        "DATABASE_URL",
        "STORE_ENDPOINT",
        "STORE_ACCESS_KEY",
        "UNIMATRIX_PUB",
    ] {
        assert!(get(n).optional, "{n} 選填");
    }
    for n in ["UNIMATRIX_DATABASE_URL", "UNIMATRIX_KEY", "CLI_REQ"] {
        assert!(!get(n).optional, "{n} 必填");
    }
    assert!(!a.env.iter().any(|e| e.name == "UNIMATRIX_EVAL_ONLY"), "eval 不在建置的 crate 中");
    assert_eq!(get("UNIMATRIX_BIND").image_value.as_deref(), Some("0.0.0.0:8080"));
    assert_eq!(
        get("UNIMATRIX_PDFIUM_LIB").image_value.as_deref(),
        Some("/usr/local/lib/libpdfium.so")
    );
    assert!(get("UNIMATRIX_DATABASE_URL").image_value.is_none());
    let env = crate::dockerfile_env(dockerfile);
    assert_eq!(env.get("FROM_BASE").map(String::as_str), Some("x"), "繼承前面的階段");
    assert!(!env.contains_key("BUILD_ONLY"), "建置階段的 ENV 不算");
    let legacy = crate::dockerfile_env("FROM alpine\nENV MODE production\nENV A=\"x y\" B='z'\n");
    assert_eq!(
        (legacy["MODE"].as_str(), legacy["A"].as_str(), legacy["B"].as_str()),
        ("production", "x y", "z")
    );
}

// Info: (20261219 - Luphia) FR-ENV-20（ADR 0044）：compose 引用的 CALOUD_GEN_* 與資料庫密碼由平臺產生
#[test]
fn generated_names_in_compose() {
    let c = "services:\n  web:\n    environment:\n      JWT_SECRET: ${CALOUD_GEN_JWT_SECRET}\n      A: $CALOUD_GEN_A\n      B: ${CALOUD_GEN_B:-x}\n      DB: postgres://app:${CALOUD_DB_PASSWORD}@db/app\n      NO: ${CALOUD_GEN_}\n      OTHER: ${CALOUD_GENX}\n      DUP: ${CALOUD_GEN_A}\n";
    assert_eq!(
        crate::generated_names(c),
        ["CALOUD_DB_PASSWORD", "CALOUD_GEN_A", "CALOUD_GEN_B", "CALOUD_GEN_JWT_SECRET"]
    );
    assert!(crate::generated_names("services: {}\n").is_empty());
}

// Info: FR-AN-14：純靜態網站的網站資料夾、發布範圍與 nginx 設定
#[test]
fn static_site_rules() {
    let finding = |a: &Analysis, key: &str| a.findings.iter().find(|f| f.key == key).cloned();

    // 專案根目錄：整個根目錄發布（以 . 開頭的刪除），提醒其他檔案也會公開
    let root = Repo::new(
        "static-root",
        &[("index.html", "<h1>hi</h1>"), ("README.md", "x"), (".env", "SECRET=1")],
    );
    let a = root.analyze("");
    assert_eq!(a.source, Source::Static);
    assert_eq!(public(&a).port, Some(80));
    let c = a.compose.clone().unwrap();
    assert!(c.contains("COPY . /usr/share/nginx/html"), "{c}");
    assert!(c.contains("-name '.*' -prune -exec rm -rf {} +"), "刪除以 . 開頭的檔案：{c}");
    assert!(c.contains("absolute_redirect off;"), "{c}");
    assert!(!c.contains('$'), "compose 會替換 $：{c}");
    assert!(finding(&a, "static_root").is_some());

    // 約定資料夾：只複製 public/；根目錄的其他檔案不發布
    let pubdir = Repo::new("static-public", &[("public/index.html", "<h1>hi</h1>"), ("README.md", "x")]);
    let a = pubdir.analyze("");
    assert_eq!(a.source, Source::Static);
    let c = a.compose.clone().unwrap();
    assert!(c.contains("COPY public/ /usr/share/nginx/html"), "{c}");
    assert!(finding(&a, "static_root").is_none());
    assert!(finding(&a, "port").unwrap().message.contains("`public/`"));

    // 多個候選：依序採用第一個，列出其他候選並需確認
    let many = Repo::new(
        "static-many",
        &[("docs/index.html", "d"), ("dist/index.html", "x"), ("site/index.html", "s")],
    );
    let a = many.analyze("");
    assert!(a.compose.clone().unwrap().contains("COPY site/ /usr/share/nginx/html"));
    let f = finding(&a, "static_dir").unwrap();
    assert_eq!(f.confidence, Confidence::Low);
    assert!(f.message.contains("`dist/`") && f.message.contains("`docs/`"), "{}", f.message);
    assert!(a.needs_confirmation);

    // 404.html／200.html（單頁應用優先）
    let nf = Repo::new("static-404", &[("public/index.html", "i"), ("public/404.html", "n")]);
    let c = nf.analyze("").compose.unwrap();
    assert!(c.contains("error_page 404 /404.html;") && !c.contains("=200"), "{c}");
    let spa = Repo::new(
        "static-spa",
        &[("dist/index.html", "i"), ("dist/200.html", "i"), ("dist/404.html", "n")],
    );
    let c = spa.analyze("").compose.unwrap();
    assert!(c.contains("error_page 404 =200 /200.html;") && !c.contains("/404.html"), "{c}");
    let plain = Repo::new("static-plain", &[("index.html", "i")]);
    assert!(!plain.analyze("").compose.unwrap().contains("error_page"));

    // 指定根目錄為網站資料夾（FR-AN-06）
    let nested = Repo::new("static-nested", &[("web/site/index.html", "i"), ("package.json", "{}")]);
    let a = nested.analyze("web/site");
    assert_eq!(a.source, Source::Static);
    assert!(a.compose.clone().unwrap().contains("COPY . /usr/share/nginx/html"));

    // 有語言標記檔時不是純靜態網站
    let node = Repo::new(
        "static-node",
        &[
            ("public/index.html", "i"),
            ("package.json", r#"{"scripts":{"start":"node server.js"}}"#),
            ("server.js", ""),
        ],
    );
    assert_ne!(node.analyze("").source, Source::Static);

    // package.json 只用來跑測試（沒有 start、伺服器套件與進入點）：仍是純靜態網站（M9-41）
    let tooling = Repo::new(
        "static-node-tests",
        &[
            ("index.html", "i"),
            ("app.js", "x"),
            ("test/parser.test.js", "t"),
            (
                "package.json",
                r#"{"name":"view","scripts":{"test":"node --test test/parser.test.js"},"engines":{"node":"18"}}"#,
            ),
        ],
    );
    let a = tooling.analyze("");
    assert_eq!(a.source, Source::Static);
    assert!(a.compose.clone().unwrap().contains("COPY . /usr/share/nginx/html"));
    assert!(finding(&a, "static_node").is_some());
    assert_eq!(
        a.verify.test.as_ref().map(|t| t.command.as_str()),
        Some("npm run test"),
        "測試照常執行"
    );
    let in_public = Repo::new(
        "static-node-public",
        &[
            ("public/index.html", "i"),
            ("package.json", r#"{"devDependencies":{"eslint":"9"}}"#),
        ],
    );
    assert!(in_public
        .analyze("")
        .compose
        .unwrap()
        .contains("COPY public/ /usr/share/nginx/html"));
    // 任一跡象顯示要啟動 Node 服務：不改判
    for (name, pkg, extra) in [
        ("static-node-start", r#"{"scripts":{"start":"node app.js"}}"#, None),
        ("static-node-build", r#"{"scripts":{"build":"vite build"}}"#, None),
        ("static-node-express", r#"{"dependencies":{"express":"4"}}"#, None),
        ("static-node-main", r#"{"main":"srv.js"}"#, Some(("srv.js", "x"))),
        ("static-node-index", "{}", Some(("index.js", "x"))),
    ] {
        let mut files = vec![("index.html", "i"), ("package.json", pkg)];
        files.extend(extra);
        assert_ne!(Repo::new(name, &files).analyze("").source, Source::Static, "{name}");
    }

    // M9-42：沒有 start、進入點也不存在 → 解析錯誤（不等部署後重啟）
    let no_entry = Repo::new(
        "node-no-entry",
        &[("package.json", r#"{"scripts":{"test":"node --test"}}"#), ("src/app.js", "x")],
    );
    let a = no_entry.analyze("");
    assert!(a.errors.iter().any(|e| e.contains("`index.js` 也不存在")), "{:?}", a.errors);
    assert!(a.needs_confirmation);
    let main_missing = Repo::new("node-main-missing", &[("package.json", r#"{"main":"./srv.js"}"#)]);
    assert!(main_missing.analyze("").errors.iter().any(|e| e.contains("`./srv.js`")));
    let with_entry = Repo::new("node-entry", &[("package.json", r#"{"main":"./srv.js"}"#), ("srv.js", "x")]);
    assert!(with_entry.analyze("").errors.is_empty());
    let built = Repo::new(
        "node-built-entry",
        &[("package.json", r#"{"main":"dist/index.js","scripts":{"build":"tsc"}}"#)],
    );
    assert!(built.analyze("").errors.is_empty(), "建置後才產生的進入點不算錯");

    // 找不到：建議含 index.html 的子目錄
    let other = Repo::new("static-elsewhere", &[("web/index.html", "i")]);
    let a = other.analyze("");
    assert_eq!(a.source, Source::None);
    assert!(
        a.findings.iter().any(|f| f.message.contains("`web/`")) || a.errors.iter().any(|e| e.contains("`web/`")),
        "{:?} {:?}",
        a.findings,
        a.errors
    );
}

// Info: (20261226 - Luphia) FR-CI-10 明示的錯誤設定不可降級成僅煙霧測試。
#[test]
fn reject_invalid_verify() {
    for text in [
        "test: [",
        "typo: true",
        "test: {image: bad!, command: test}",
        "lint: {image: node, command: ''}",
        "smoke: [https://example.org]",
        "release: [{service: missing}]",
        &"x".repeat(fs::MAX_FILE as usize + 1),
    ] {
        let r = Repo::new(
            "bad-verify",
            &[("Dockerfile", "FROM nginx\nEXPOSE 80"), (".caloud/verify.yml", text)],
        );
        let a = r.analyze("");
        assert!(a.errors.iter().any(|e| e.contains("verify.yml")));
    }
}

// Info: (20261226 - Luphia) FR-CI-10 大型專案先解析指定的測試與發布任務。
#[test]
fn verification_before_scan_limit() {
    let r = Repo::new(
        "large-verify",
        &[
            ("docker-compose.yml", "services: {web: {image: nginx, expose: [80]}}"),
            (
                ".caloud/verify.yml",
                "test: {image: node:24, command: jest}\nlint: {command: lint}\nrelease: [{service: web}]",
            ),
        ],
    );
    for i in 0..=fs::MAX_FILES {
        std::fs::write(r.0.join(format!("{i}.ts")), "").unwrap();
    }
    let a = r.analyze("");
    assert!(has(&a, "scan_truncated") && a.needs_confirmation);
    assert!(a.verify.custom && a.verify.test.is_some() && a.verify.lint.is_some());
    assert_eq!(a.verify.release.len(), 1);
}

// Info: (20261227 - Luphia) FR-CI-12 失敗不能解除鎖定或重跑測試。
#[test]
fn cargo_lock_decides_verification_once() {
    let manifest = ("Cargo.toml", "[package]\nname='demo'\nversion='1.0.0'\n");
    let locked = Repo::new("cargo-locked", &[manifest, ("Cargo.lock", "version = 4")]);
    let unlocked = Repo::new("cargo-unlocked", &[manifest]);
    assert_eq!(locked.analyze("").verify.test.unwrap().command, "cargo test --locked");
    assert_eq!(unlocked.analyze("").verify.test.unwrap().command, "cargo test");
}

// Info: (20261229 - Luphia) FR-OPS-44
#[test]
fn private_probe_has_no_website() {
    let yaml = format!(
        "x-caloud-tpm: required\nx-caloud-http: private\nservices:\n  node:\n    image: borg@sha256:{}\n    expose: ['8080']\n",
        "a".repeat(64)
    );
    let a = Repo::new("private-probe", &[(".caloud/compose.yml", &yaml)]).analyze("");
    assert!(a.findings.iter().any(|f| f.message.contains("不公開網站")));
}
