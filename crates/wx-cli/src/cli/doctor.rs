//! `wx doctor` — 环境 / 密钥 / 分片健康检查（多数项无需 daemon）

use anyhow::Result;
use serde_json::json;
use std::path::Path;
use std::process::Command;

use crate::config;
use crate::scanner::{self, KeyEntry};

#[derive(Debug)]
struct Check {
    name: String,
    ok: bool,
    detail: String,
    fix: Option<String>,
    missing_sources: Vec<String>,
}

impl Check {
    fn known_key_gap(&self) -> bool {
        !self.missing_sources.is_empty()
            && self
                .missing_sources
                .iter()
                .all(|s| !requires_database(s) || !wx_core::meta::shard_relevant(s, Some(false)))
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    #[test]
    fn only_optional_or_official_missing_keys_are_known_gaps() {
        let mut check = Check {
            name: String::new(),
            ok: false,
            detail: String::new(),
            fix: None,
            missing_sources: vec![
                "migrate/synthetic.db".into(),
                "message/biz_message_0.db".into(),
            ],
        };
        assert!(check.known_key_gap());
        check.missing_sources.push("message/message_0.db".into());
        assert!(!check.known_key_gap());
        check.missing_sources.clear();
        assert!(!check.known_key_gap());
    }

    #[test]
    fn probes_configured_sqlcipher_libraries_and_classifies_failures() {
        const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
        const WRONG: &str = "2222222222222222222222222222222222222222222222222222222222222222";
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root = std::env::temp_dir().join(format!("wx-doctor-probe-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let fixture = Fixture(root);
        assert!(pending_check(&fixture.0).ok);
        std::fs::write(fixture.0.join("pending_keys.json"), []).unwrap();
        assert!(!pending_check(&fixture.0).ok);
        let database = |rel: &str, configured_key: &str| {
            let path = fixture.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.execute_batch(&format!(
                "PRAGMA key=\"x'{KEY}'\"; CREATE TABLE synthetic(id INTEGER);"
            ))
            .unwrap();
            KeyEntry {
                db_name: rel.into(),
                enc_key: configured_key.into(),
                salt: String::new(),
            }
        };
        let known = [
            database("session/session.db", KEY),
            database("migrate/synthetic.db", WRONG),
            database("message/message_resource.db", WRONG),
            database("message/media_2.db", WRONG),
            database("message/message_0.db", WRONG),
        ];
        assert!(sqlcipher_check(&fixture.0, &known[..1]).ok);
        let optional = sqlcipher_check(&fixture.0, &known[..2]);
        assert!(!optional.ok);
        assert!(optional.known_key_gap());
        for entry in &known[2..] {
            let required = sqlcipher_check(&fixture.0, std::slice::from_ref(entry));
            assert!(!required.ok);
            assert!(!required.known_key_gap());
        }
        let check = sqlcipher_check(&fixture.0, &known);
        assert!(!check.ok);
        assert!(!check.known_key_gap());
        assert_eq!(
            check
                .missing_sources
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            known[1..]
                .iter()
                .map(|entry| entry.db_name.as_str())
                .collect::<Vec<_>>()
        );
        assert!(check.detail.contains("已验证 1/5 个库"));
        assert!(!check.detail.contains(KEY));
        assert!(!check.detail.contains(WRONG));
    }
}

pub fn cmd_doctor(json: bool, fix: bool, disk: bool) -> Result<()> {
    if disk {
        let mut audit = crate::disk::audit(&config::cli_dir())?;
        let path = config::cli_dir().join("state.db");
        if path.exists() {
            let sync = if audit.items.contains_key("config.json") {
                config::load_config()?.sync
            } else {
                config::SyncConfig::default()
            };
            let (rows, over) = wx_core::state::journal_usage(&path, sync.journal_limit)?;
            if over {
                anyhow::bail!("同步日志超过单账号 sync.journal_limit，请检查同步配置和裁剪状态");
            }
            audit.journal_rows = Some(rows);
        }
        let ok = audit.unexpected.is_empty() && !audit.logs_over_quota && !audit.data_over_quota;

        if !ok {
            anyhow::bail!("磁盘审计失败；移走白名单外文件，清理旧日志后重试 wx doctor --disk");
        }
        let mut meta = wx_core::model::Meta::default();
        if audit.items.contains_key("pending_keys.json") {
            let message = "pending_keys.json 临时、应尽快迁移";
            if !json {
                eprintln!("{message}");
            }
            meta.warnings.push(wx_core::model::Warning {
                code: "pending_keys".into(),
                source: Some("pending_keys.json".into()),
                message: message.into(),
            });
        }
        let response = wx_core::model::ListResponse {
            data: vec![audit],
            meta,
            next_cursor: None,
        };
        super::output::print_value(
            &serde_json::to_value(response)?,
            &super::output::resolve(json),
        )?;
        return Ok(());
    }
    let mut checks = run_checks();
    if config::cli_dir().join("models/ocr").is_dir() {
        checks.push(Check {
            name: "旧 OCR 模型目录".into(),
            ok: true,
            detail: "系统 OCR 已启用，可手动删除 ~/.wechatcli/models/ocr/".into(),
            fix: None,
            missing_sources: Vec::new(),
        });
    }
    if json {
        let arr: Vec<_> = checks
            .iter()
            .map(|c| {
                json!({
                    "name": c.name,
                    "ok": c.ok,
                    "detail": c.detail,
                    "fix": c.fix,
                    "missing_sources": c.missing_sources,
                    "known_key_gap": c.known_key_gap(),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&wx_core::query::contract::envelope(
                json!({ "checks": arr })
            )?)?
        );
    } else {
        for c in &checks {
            let icon = if c.ok { "✓" } else { "✗" };
            println!("{}  {:<28} {}", icon, c.name, c.detail);
        }
        if fix {
            let fixes: Vec<_> = checks
                .iter()
                .filter(|c| !c.ok)
                .filter_map(|c| c.fix.as_ref())
                .collect();
            if !fixes.is_empty() {
                println!("\n--- 修复建议 ---");
                for f in fixes {
                    println!("{f}");
                }
            }
        }
        let all_ok = checks.iter().all(|c| c.ok);
        if all_ok {
            println!("\n全部检查通过。");
        } else {
            println!(
                "\n存在未通过项。补密钥：{}\n\
                 （本机 GUI Terminal + 等待时打开相关聊天；SIP 无需关闭）",
                config::RECOMMENDED_KEY_EXTRACT
            );
        }
    }
    Ok(())
}

fn pending_check(root: &Path) -> Check {
    let ok = matches!(std::fs::symlink_metadata(root.join("pending_keys.json")),Err(e) if e.kind()==std::io::ErrorKind::NotFound);
    let hint="运行一次 wx keychain authorize 完成迁移；若账号已变更，确认后删除 ~/.wechatcli/pending_keys.json";
    Check {
        name: "临时密钥文件".into(),
        ok,
        detail: if ok { "无残留".into() } else { hint.into() },
        fix: (!ok).then(|| hint.into()),
        missing_sources: vec![],
    }
}

fn run_checks() -> Vec<Check> {
    let mut out = vec![pending_check(&config::cli_dir())];
    let _ = wx_core::keystore::configure_interaction(false);

    let access = config::check_container();
    out.push(Check { missing_sources: Vec::new(), name:"完全磁盘访问权限".into(), ok:access.is_ok(), detail:access.err().map(|e|e.to_string()).unwrap_or_else(||"容器可读".into()), fix:Some("系统设置 → 隐私与安全性 → 完全磁盘访问权限：授权运行 wx 的终端并重启；Claude 应用的终端面板通常无权限，sudo 子进程继承发起应用权限".into()) });
    // WeChat process
    let wechat_pid = find_wechat_pid();
    out.push(Check {
        missing_sources: Vec::new(),
        name: "WeChat 进程".into(),
        ok: wechat_pid.is_some(),
        detail: wechat_pid
            .map(|p| format!("PID {p}"))
            .unwrap_or_else(|| "未运行".into()),
        fix: Some("请先登录并保持微信运行".into()),
    });

    // SIP — 非致命；状态仅供参考
    #[cfg(target_os = "macos")]
    {
        let sip = Command::new("csrutil").arg("status").output().ok();
        let text = sip
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        let detail = if text.is_empty() {
            "未知（取钥不依赖关闭 SIP；请用本机 Terminal + sudo）".into()
        } else {
            format!("{} — 取钥看 task_for_pid/TCC，不依赖关 SIP", text.trim())
        };
        out.push(Check {
            missing_sources: Vec::new(),
            name: "SIP".into(),
            ok: true,
            detail,
            fix: None,
        });
    }

    // codesign
    #[cfg(target_os = "macos")]
    {
        let sig = Command::new("codesign")
            .args(["-dvv", "/Applications/WeChat.app"])
            .output()
            .ok();
        let err = sig
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.stderr).to_string())
            .unwrap_or_default();
        let kind = if err.contains("adhoc") || err.contains("Signature=adhoc") {
            "ad-hoc"
        } else if err.contains("runtime") || err.contains("0x10000") {
            "Hardened Runtime"
        } else if err.is_empty() {
            "未安装/无法读取"
        } else {
            "其他"
        };
        let (ok, detail) = match kind {
            "Hardened Runtime" => (true, "Hardened Runtime（官方完整签名，推荐）"),
            "ad-hoc" => (true, "ad-hoc（建议恢复官方微信以保留截图等功能）"),
            other => (false, other),
        };
        out.push(Check {
            missing_sources: Vec::new(),
            name: "WeChat 签名".into(),
            ok,
            detail: detail.into(),
            fix: Some("如需取钥切勿原地重签名 /Applications/WeChat.app，请运行 sh scripts/macos-temp-extract.sh --run 通过临时副本一次性取钥".into()),
        });
    }

    // lldb
    #[cfg(target_os = "macos")]
    {
        let has_lldb = Command::new("which")
            .arg("lldb")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        out.push(Check {
            missing_sources: Vec::new(),
            name: "lldb".into(),
            ok: has_lldb,
            detail: if has_lldb {
                "可用".into()
            } else {
                "未找到".into()
            },
            fix: Some("xcode-select --install".into()),
        });
    }

    // config
    let cfg = config::load_config().ok();
    out.push(Check {
        missing_sources: Vec::new(),
        name: "config.json".into(),
        ok: cfg.is_some(),
        detail: cfg
            .as_ref()
            .map(|c| c.db_dir.display().to_string())
            .unwrap_or_else(|| "未找到，请先 wx init".into()),
        fix: Some("wx init".into()),
    });

    if let Some(c) = &cfg {
        let mut known = Vec::new();
        let access = wx_core::keystore::load_keys(&c.db_dir);
        let (ok, detail) = match access {
            Ok(keys) if keys.is_empty() => (false, "条目不存在".into()),
            Ok(keys) => {
                known = keys
                    .into_iter()
                    .map(|(db_name, enc_key)| KeyEntry {
                        db_name,
                        enc_key,
                        salt: String::new(),
                    })
                    .collect();
                (true, "ok".into())
            }
            Err(e) => {
                let error = wx_core::Error::from_anyhow(&e);
                (false, format!("{}: {}", error.code, error.message))
            }
        };
        out.push(Check {
            missing_sources: Vec::new(),
            name: "钥匙串访问".into(),
            ok,
            detail,
            fix: Some(wx_core::keystore::AUTH_HINT.into()),
        });
        if !ok {
            return out;
        }

        // keys + missing shards
        out.push(wechat_version_check(
            &c.wechat_version,
            &config::wechat_version(),
        ));
        let n_keys = known.len();
        out.push(Check {
            missing_sources: Vec::new(),
            name: "数据库密钥".into(),
            ok: n_keys > 0,
            detail: format!("{n_keys} 个密钥"),
            fix: Some(config::RECOMMENDED_KEY_EXTRACT.into()),
        });

        let missing = scanner::list_missing_encrypted_dbs(&c.db_dir, &known);
        for (label, prefix) in [
            ("消息", "message/message_"),
            ("会话", "session/"),
            ("联系人", "contact/"),
            ("语音(media)", "message/media_"),
        ] {
            let group: Vec<_> = missing
                .iter()
                .filter(|m| m.rel.replace('\\', "/").starts_with(prefix))
                .collect();
            out.push(Check {
                missing_sources: Vec::new(),
                name: format!("密钥覆盖/{label}"),
                ok: n_keys > 0 && group.is_empty(),
                detail: format!(
                    "缺失 {} 个：{}",
                    group.len(),
                    group
                        .iter()
                        .map(|m| m.rel.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                fix: Some(config::RECOMMENDED_KEY_EXTRACT.into()),
            });
        }
        let critical: Vec<_> = missing
            .iter()
            .filter(|m| scanner::is_critical_missing_db(&m.rel))
            .cloned()
            .collect();
        let optional: Vec<_> = missing
            .iter()
            .filter(|m| !scanner::is_critical_missing_db(&m.rel))
            .cloned()
            .collect();

        if critical.is_empty() {
            out.push(Check {
                missing_sources: Vec::new(),
                name: "关键分片密钥".into(),
                ok: n_keys > 0,
                detail: if n_keys > 0 {
                    "聊天 / session / contact 齐全".into()
                } else {
                    "无密钥".into()
                },
                fix: None,
            });
        } else {
            let preview = format!(
                "{}；公众号分片缺失时公众号消息不可读",
                format_missing_preview(&critical, critical.len())
            );
            let total_mb: f64 =
                critical.iter().map(|m| m.size as f64).sum::<f64>() / (1024.0 * 1024.0);
            out.push(Check {
                // 必须填入缺失路径：known_key_gap() 据此判断是否只缺公众号/可选库。
                missing_sources: critical.iter().map(|m| m.rel.clone()).collect(),
                name: "关键分片密钥".into(),
                ok: false,
                detail: format!(
                    "{} 个缺失（约 {:.0}MB）：{}",
                    critical.len(),
                    total_mb,
                    preview
                ),
                fix: Some(format!(
                    "{}\n\
                     等待期间在微信中打开对应聊天（触发冷分片加载）：\n\
                     {}",
                    config::RECOMMENDED_KEY_EXTRACT,
                    critical
                        .iter()
                        .take(8)
                        .map(|m| format!("  · {} ({})", m.rel, scanner::format_db_size(m.size)))
                        .collect::<Vec<_>>()
                        .join("\n")
                )),
            });
        }

        if !critical.is_empty() {
            out.last_mut().unwrap().missing_sources =
                critical.iter().map(|m| m.rel.clone()).collect();
        }

        if !optional.is_empty() {
            let preview = format_missing_preview(&optional, 4);
            out.push(Check {
                missing_sources: Vec::new(),
                name: "旁路库密钥".into(),
                ok: true, // 不阻断日常查询
                detail: format!("{} 个可选缺失（如 migrate/*）：{}", optional.len(), preview),
                fix: Some(format!(
                    "一般可忽略；若需要再 {}",
                    config::RECOMMENDED_KEY_EXTRACT
                )),
            });
        }

        if !optional.is_empty() {
            out.last_mut().unwrap().missing_sources =
                optional.iter().map(|m| m.rel.clone()).collect();
        }

        out.push(sqlcipher_check(&c.db_dir, &known));

        let fts = known
            .iter()
            .any(|entry| entry.db_name == "message/message_fts.db");
        out.push(Check {
            missing_sources: Vec::new(),
            name: "message_fts 密钥".into(),
            ok: fts,
            detail: if fts {
                "已配置".into()
            } else {
                "缺失".into()
            },
            fix: Some(config::RECOMMENDED_KEY_EXTRACT.into()),
        });
    }

    let status = super::transport::daemon_status();
    out.push(daemon_check(
        status["running"] == true,
        status["socket_ok"] == true,
    ));

    out
}

fn daemon_check(running: bool, socket_ok: bool) -> Check {
    let ok = !running || socket_ok;
    Check {
        missing_sources: Vec::new(),
        name: "daemon socket".into(),
        ok,
        detail: if !running {
            "未运行（下次查询自动启动）"
        } else if socket_ok {
            "运行中，响应正常"
        } else {
            "进程运行中但 socket 无响应"
        }
        .into(),
        fix: (!ok).then(|| "运行 wx daemon stop 后重试查询；检查 wx daemon logs -n 50".into()),
    }
}

#[test]
fn daemon_health_states() {
    for socket in [false, true] {
        assert!(daemon_check(false, socket).ok);
    }
    assert!(daemon_check(true, true).ok);
    let failed = daemon_check(true, false);
    assert!(!failed.ok);
    assert!(failed.fix.is_some());
}

const INVALID_DB_PATH: &str = "<无效相对路径>";

fn requires_database(rel: &str) -> bool {
    let normalized = rel.replace('\\', "/");
    normalized == INVALID_DB_PATH
        || scanner::is_critical_missing_db(&normalized)
        || normalized == "message/message_resource.db"
        || normalized
            .strip_prefix("message/media_")
            .and_then(|n| n.strip_suffix(".db"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn sqlcipher_check(db_dir: &Path, known: &[KeyEntry]) -> Check {
    let mut check = Check {
        name: "SQLCipher 在线打开".into(),
        ok: true,
        detail: String::new(),
        fix: None,
        missing_sources: Vec::new(),
    };
    let mut invalid_paths = 0;
    for entry in known {
        let rel = entry.db_name.replace('\\', "/");
        if rel.is_empty()
            || rel.contains(':')
            || rel.split('/').any(|part| {
                part.is_empty() || part == "." || part == ".." || part.chars().any(char::is_control)
            })
        {
            invalid_paths += 1;
            continue;
        }
        // The shared opener validates sqlite_master. Drop each connection before opening the next.
        if crate::crypto::sqlcipher::open_encrypted_readonly(&db_dir.join(&rel), &entry.enc_key)
            .is_err()
        {
            check.missing_sources.push(rel);
        }
    }
    check.ok = invalid_paths == 0 && check.missing_sources.is_empty();
    check.detail = format!(
        "已验证 {}/{} 个库",
        known.len() - invalid_paths - check.missing_sources.len(),
        known.len()
    );
    if !check.missing_sources.is_empty() {
        check.detail.push_str("；打开失败：");
        check.detail.push_str(&check.missing_sources.join("、"));
    }
    if invalid_paths > 0 {
        check
            .detail
            .push_str(&format!("；{invalid_paths} 个无效相对路径"));
        // Invalid paths are never treated as optional gaps.
        check.missing_sources.push(INVALID_DB_PATH.into());
    }
    if !check.ok {
        check.fix = Some("请核对失败库的配置和密钥，再运行 wx doctor --json".into());
    }
    check
}

fn format_missing_preview(items: &[scanner::MissingDb], max: usize) -> String {
    let parts: Vec<String> = items
        .iter()
        .take(max)
        .map(|m| format!("{} ({})", m.rel, scanner::format_db_size(m.size)))
        .collect();
    if items.len() > max {
        format!("{} …+{}", parts.join(", "), items.len() - max)
    } else {
        parts.join(", ")
    }
}

fn find_wechat_pid() -> Option<u32> {
    let out = Command::new("pgrep").args(["-x", "WeChat"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .parse()
        .ok()
}

fn wechat_version_check(recorded: &str, current: &str) -> Check {
    let ok = recorded.is_empty() || recorded == current;
    let detail = match (recorded, current) {
        ("", _) => "未记录，下次取钥时写入",
        (_, "") => "无法读取当前版本",
        _ if ok => "版本一致",
        _ => "版本已变化",
    };
    Check {
        name: "微信版本变化".into(),
        ok,
        detail: detail.into(),
        fix: (!ok)
            .then(|| "请检查微信安装与 SQLCipher 在线打开状态。仅在缺钥时才需重新取钥".into()),
        missing_sources: Vec::new(),
    }
}

#[cfg(test)]
mod version_tests {
    use super::wechat_version_check;

    #[test]
    fn only_failed_version_checks_have_a_fix() {
        for (recorded, current, detail) in [
            ("", "4.2.0", "未记录，下次取钥时写入"),
            ("4.2.0", "4.2.0", "版本一致"),
        ] {
            let check = wechat_version_check(recorded, current);
            assert!(check.ok);
            assert_eq!(check.detail, detail);
            assert!(check.fix.is_none());
        }
        for (current, detail) in [("4.2.1", "版本已变化"), ("", "无法读取当前版本")] {
            let check = wechat_version_check("4.2.0", current);
            assert!(!check.ok);
            assert_eq!(check.detail, detail);
            assert!(check.fix.is_some());
        }
    }
}
