//! CLI：薄客戶端。把 argv 轉成 IPC 請求，印出一行 JSON，依錯誤碼回傳退出碼。
//!
//! 契約 §6：
//! - 所有輸出都是單一 JSON 物件（`help` 除外）；
//! - 寫入類指令需要 daemon；`status` / `probe` / `version` / `log tail` /
//!   `reset-all --force` 等可在 daemon 未運行時降級執行；
//! - 退出碼：0 成功、1 一般錯誤、2 參數、3 daemon 未運行、4 平台/節點、5 寫入失敗。

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::{paths, Profile, ZoneMap};
use crate::ipc::{self, Response};
use crate::log;
use crate::snapshot::{RestoreHook, Snapshot};
use crate::util::fs_abstraction::RealFs;
use crate::util::{Error, ErrorCode, Result};

/// CLI 入口；回傳退出碼。
pub fn run(args: Vec<String>) -> i32 {
    match execute(args) {
        Ok(code) => code,
        Err(err) => {
            print_response(&Response::failure(&err));
            err.code.exit_code()
        }
    }
}

fn print_response(response: &Response) {
    match serde_json::to_string(response) {
        Ok(text) => println!("{text}"),
        Err(_) => {
            println!("{{\"ok\":false,\"schema_version\":2,\"error\":{{\"code\":\"E_INTERNAL\"}}}}")
        }
    }
}

fn success(data: Value) -> Response {
    Response::success(data)
}

fn execute(args: Vec<String>) -> Result<i32> {
    let mut index = 0usize;
    let mut socket = paths::socket();
    let mut timeout_ms: u64 = 8_000;
    let mut quiet = false;
    while index < args.len() {
        match args[index].as_str() {
            "--socket" => {
                index += 1;
                socket = args
                    .get(index)
                    .cloned()
                    .ok_or_else(|| Error::new(ErrorCode::BadArg, "--socket 需要路徑"))?;
            }
            "--timeout-ms" => {
                index += 1;
                timeout_ms = args
                    .get(index)
                    .and_then(|text| text.parse().ok())
                    .ok_or_else(|| Error::new(ErrorCode::BadArg, "--timeout-ms 需要整數"))?;
            }
            "--quiet" => quiet = true,
            _ => break,
        }
        index += 1;
    }
    let Some(command) = args.get(index).cloned() else {
        print_help();
        return Ok(2);
    };
    let rest: Vec<String> = args.iter().skip(index + 1).cloned().collect();

    if command == "help" || command == "--help" || command == "-h" {
        print_help();
        return Ok(0);
    }

    let tokens = Tokens::parse(&rest)?;
    let (cmd, args_value) = to_request(&command, &tokens)?;
    if cmd == "__help" {
        print_help();
        return Ok(0);
    }
    let timeout = match (cmd.as_str(), args_value.get("sub").and_then(Value::as_str)) {
        ("log", Some("export")) => 120_000,
        ("update", Some("download")) => 200_000,
        ("update", Some("check")) => 30_000,
        ("probe", _) => 20_000,
        _ => timeout_ms,
    };

    let response = match ipc::call(
        &socket,
        &cmd,
        args_value.clone(),
        Duration::from_millis(timeout),
    ) {
        Ok(response) => response,
        Err(err) if err.code == ErrorCode::DaemonDown => match offline(&cmd, &args_value) {
            Some(result) => match result {
                Ok(data) => success(data),
                Err(offline_err) => Response::failure(&offline_err),
            },
            None => Response::failure(&err),
        },
        Err(err) => Response::failure(&err),
    };

    if quiet {
        if response.ok {
            println!("ok");
        } else {
            println!(
                "{}",
                response
                    .error
                    .as_ref()
                    .map(|error| error.code.clone())
                    .unwrap_or_default()
            );
        }
    } else {
        print_response(&response);
    }
    Ok(if response.ok {
        0
    } else {
        response
            .error
            .as_ref()
            .and_then(|error| ErrorCode::parse(&error.code))
            .map(ErrorCode::exit_code)
            .unwrap_or(1)
    })
}

fn print_help() {
    println!(
        "hyper_tunerd {} — HyperThermal & CoreTuner Pro\n\
         用法：hyper_tunerd <指令> [參數]\n\
         \n\
         狀態：status、probe [--deep]、version\n\
         溫控：set-temp-mode <stock|custom|bypass> [--i-understand-the-risk]\n\
             ：thermal-curve get|set <cpu|gpu|battery> [json_file]\n\
             ：failsafe get|set <standard|conservative>\n\
         鎖頻：lock-cpu <policy> <min> <max> <governor>\n\
             ：lock-gpu <min> <max> [governor]\n\
             ：set-core-online <cpu> <0|1>\n\
             ：apply-plan [--file <path>] [--dry-run]\n\
         設定：profile list|get <name>|set <name> <json>|delete <name>|apply <name>\n\
             ：app-rule list|set <pkg> <json|@file>|delete <pkg>\n\
         日誌：log tail [--lines N]、log export --dest <絕對路徑> [--hours 1|6|24] [--overwrite] [--mkdir]\n\
         檔案：fs-list --dir <絕對路徑>、fs-mkdir --dir <絕對路徑>\n\
         更新：update status|check|download --url <https> --sha256 <hex>|install --zip <path>\n\
         救援：reset-all [--force]、safe-mode get|clear、dry-run <寫入指令>\n",
        env!("CARGO_PKG_VERSION")
    );
}

/// 簡易 argv 解析。
#[derive(Debug, Clone, Default)]
struct Tokens {
    positional: Vec<String>,
    flags: BTreeMap<String, Option<String>>,
}

impl Tokens {
    fn parse(rest: &[String]) -> Result<Self> {
        let mut tokens = Self::default();
        let mut index = 0usize;
        while index < rest.len() {
            let token = &rest[index];
            if let Some(name) = token.strip_prefix("--") {
                if let Some((key, value)) = name.split_once('=') {
                    tokens
                        .flags
                        .insert(key.to_string(), Some(value.to_string()));
                } else if takes_value(name)
                    && rest
                        .get(index + 1)
                        .is_some_and(|next| !next.starts_with('-'))
                {
                    index += 1;
                    tokens
                        .flags
                        .insert(name.to_string(), Some(rest[index].clone()));
                } else {
                    tokens.flags.insert(name.to_string(), None);
                }
            } else {
                tokens.positional.push(token.clone());
            }
            index += 1;
        }
        Ok(tokens)
    }

    fn pos(&self, index: usize) -> Option<&str> {
        self.positional.get(index).map(String::as_str)
    }

    fn require_pos(&self, index: usize, name: &str) -> Result<String> {
        self.pos(index)
            .map(str::to_string)
            .ok_or_else(|| Error::new(ErrorCode::BadArg, format!("缺少參數 {name}")))
    }

    fn value(&self, name: &str) -> Option<String> {
        self.flags.get(name).cloned().flatten()
    }

    fn has(&self, name: &str) -> bool {
        self.flags.contains_key(name)
    }
}

fn takes_value(name: &str) -> bool {
    matches!(
        name,
        "lines"
            | "dest"
            | "hours"
            | "dir"
            | "url"
            | "sha256"
            | "zip"
            | "file"
            | "socket"
            | "timeout-ms"
            | "log-level"
            | "config-dir"
    )
}

fn read_json_file(path: &str) -> Result<Value> {
    let text =
        std::fs::read_to_string(path).map_err(|err| Error::io(ErrorCode::BadArg, &err, path))?;
    serde_json::from_str(&text)
        .map_err(|err| Error::new(ErrorCode::BadArg, format!("JSON 解析失敗（{path}）：{err}")))
}

fn read_stdin_json() -> Result<Value> {
    use std::io::Read;
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|err| Error::io(ErrorCode::BadArg, &err, "stdin"))?;
    serde_json::from_str(&text)
        .map_err(|err| Error::new(ErrorCode::BadArg, format!("stdin JSON 解析失敗：{err}")))
}

fn to_request(command: &str, tokens: &Tokens) -> Result<(String, Value)> {
    let args = match command {
        "status" => json!({}),
        "version" => json!({}),
        "probe" => json!({"deep": tokens.has("deep")}),
        "apply-config" => json!({}),
        "set-temp-mode" => json!({
            "mode": tokens.require_pos(0, "mode")?,
            "ack": tokens.has("i-understand-the-risk"),
        }),
        "lock-cpu" => json!({
            "policy": number(&tokens.require_pos(0, "policy")?)?,
            "min_khz": number(&tokens.require_pos(1, "min_khz")?)?,
            "max_khz": number(&tokens.require_pos(2, "max_khz")?)?,
            "governor": tokens.pos(3).map(str::to_string),
        }),
        "lock-gpu" => json!({
            "min_khz": number(&tokens.require_pos(0, "min_khz")?)?,
            "max_khz": number(&tokens.require_pos(1, "max_khz")?)?,
            "governor": tokens.pos(2).map(str::to_string),
        }),
        "set-core-online" => json!({
            "cpu": number(&tokens.require_pos(0, "cpu")?)?,
            "online": number(&tokens.require_pos(1, "online")?)? != 0,
        }),
        "profile" => {
            let sub = tokens.require_pos(0, "list|get|set|delete|apply")?;
            match sub.as_str() {
                "list" => json!({"sub": "list"}),
                "get" => match tokens.pos(1) {
                    Some(name) => json!({"sub": "get", "name": name}),
                    None => json!({"sub": "get"}),
                },
                "delete" => json!({"sub": "delete", "name": tokens.require_pos(1, "name")?}),
                "apply" => json!({"sub": "apply", "name": tokens.require_pos(1, "name")?}),
                "set" => {
                    let name = tokens.require_pos(1, "name")?;
                    let file = tokens.require_pos(2, "json_file")?;
                    json!({"sub": "set", "name": name, "profile": read_json_file(&file)?})
                }
                other => {
                    return Err(Error::new(
                        ErrorCode::BadArg,
                        format!("未知 profile 子指令：{other}"),
                    ))
                }
            }
        }
        "app-rule" => {
            let sub = tokens.require_pos(0, "list|set|delete")?;
            match sub.as_str() {
                "list" => json!({"sub": "list"}),
                "delete" => json!({"sub": "delete", "pkg": tokens.require_pos(1, "pkg")?}),
                "set" => {
                    let pkg = tokens.require_pos(1, "pkg")?;
                    let raw = tokens.require_pos(2, "rule_json")?;
                    let value = if let Some(path) = raw.strip_prefix('@') {
                        read_json_file(path)?
                    } else {
                        serde_json::from_str(&raw).map_err(|err| {
                            Error::new(ErrorCode::BadArg, format!("規則 JSON 解析失敗：{err}"))
                        })?
                    };
                    json!({"sub": "set", "pkg": pkg, "rule": value})
                }
                other => {
                    return Err(Error::new(
                        ErrorCode::BadArg,
                        format!("未知 app-rule 子指令：{other}"),
                    ))
                }
            }
        }
        "thermal-curve" => {
            let sub = tokens.require_pos(0, "get|set")?;
            let target = tokens.require_pos(1, "cpu|gpu|battery")?;
            if sub == "set" {
                let value = match tokens.pos(2) {
                    Some(raw) if raw.trim_start().starts_with('{') => serde_json::from_str(raw)
                        .map_err(|err| {
                            Error::new(ErrorCode::BadArg, format!("曲線 JSON 解析失敗：{err}"))
                        })?,
                    Some(path) => read_json_file(path)?,
                    None => read_stdin_json()?,
                };
                json!({"sub": "set", "target": target, "value": value})
            } else {
                json!({"sub": "get", "target": target})
            }
        }
        "failsafe" => {
            let sub = tokens.require_pos(0, "get|set")?;
            if sub == "set" {
                json!({"sub": "set", "tier": tokens.require_pos(1, "tier")?})
            } else {
                json!({"sub": "get"})
            }
        }
        "log" => {
            let sub = tokens.require_pos(0, "tail|export")?;
            if sub == "tail" {
                json!({"sub": "tail", "lines": tokens.value("lines").unwrap_or_else(|| "200".to_string())})
            } else {
                let mut args = json!({
                    "sub": "export",
                    "dest": tokens.value("dest").unwrap_or_default(),
                });
                if let Some(hours) = tokens
                    .value("hours")
                    .and_then(|text| text.parse::<u64>().ok())
                {
                    args["hours"] = json!(hours);
                }
                if tokens.has("overwrite") {
                    args["overwrite"] = json!(true);
                }
                if tokens.has("mkdir") {
                    args["mkdir"] = json!(true);
                }
                for (key, flag) in [
                    ("include_probe", "include-probe"),
                    ("include_config", "include-config"),
                    ("redact_pkg", "redact-pkg"),
                ] {
                    if tokens.has(flag) {
                        args[key] = json!(true);
                    }
                    if tokens.has(&format!("no-{flag}")) {
                        args[key] = json!(false);
                    }
                }
                args
            }
        }
        "fs-list" => json!({"dir": tokens.value("dir").unwrap_or_default()}),
        "fs-mkdir" => json!({"dir": tokens.value("dir").unwrap_or_default()}),
        "update" => {
            let sub = tokens.require_pos(0, "status|download|install")?;
            match sub.as_str() {
                "status" => json!({"sub": "status"}),
                "check" => json!({"sub": "check"}),
                "download" => json!({
                    "sub": "download",
                    "url": tokens.value("url").unwrap_or_default(),
                    "sha256": tokens.value("sha256").unwrap_or_default(),
                }),
                "install" => json!({
                    "sub": "install",
                    "zip": tokens.value("zip").unwrap_or_default(),
                    "allow_downgrade": tokens.has("allow-downgrade"),
                    "version_code": tokens
                        .value("version-code")
                        .and_then(|text| text.parse::<u64>().ok()),
                }),
                other => {
                    return Err(Error::new(
                        ErrorCode::BadArg,
                        format!("未知 update 子指令：{other}"),
                    ))
                }
            }
        }
        "reset-all" => json!({"force": tokens.has("force")}),
        "safe-mode" => {
            let sub = tokens.require_pos(0, "get|clear")?;
            json!({"sub": sub})
        }
        "apply-plan" => {
            let value = match tokens.value("file") {
                Some(path) => read_json_file(&path)?,
                None => read_stdin_json()?,
            };
            let mut object = value;
            if tokens.has("dry-run") {
                if let Value::Object(map) = &mut object {
                    map.insert("dry_run".to_string(), Value::Bool(true));
                }
            }
            object
        }
        "dry-run" => {
            let inner = tokens.require_pos(0, "command")?;
            let mut inner_tokens = tokens.clone();
            inner_tokens.positional.remove(0);
            let (inner_cmd, inner_args) = to_request(&inner, &inner_tokens)?;
            json!({"cmd": inner_cmd, "args": inner_args})
        }
        "help" => return Ok(("__help".to_string(), json!({}))),
        other => return Err(Error::new(ErrorCode::BadArg, format!("未知指令：{other}"))),
    };
    Ok((command.to_string(), args))
}

fn number(text: &str) -> Result<i64> {
    text.parse::<i64>()
        .map_err(|_| Error::new(ErrorCode::BadArg, format!("不是整數：{text}")))
}

// ── 離線降級 ────────────────────────────────────────────────────────────

fn offline(cmd: &str, args: &Value) -> Option<Result<Value>> {
    match cmd {
        "version" => Some(Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "version_code": version_code(),
            "schema_version": crate::SCHEMA_VERSION,
            "build_target": std::env::consts::ARCH,
            "git_commit": "",
        }))),
        "status" => Some(offline_status()),
        "probe" => Some(offline_probe()),
        "log" => Some(offline_log(args)),
        "reset-all" => Some(offline_reset()),
        "safe-mode" => Some(offline_safe_mode(args)),
        "thermal-curve" => Some(offline_curve(args)),
        "failsafe" => Some(offline_failsafe(args)),
        "profile" => Some(offline_profile(args)),
        "update" => Some(offline_update(args)),
        _ => None,
    }
}

/// 目前版本的 versionCode（major*10000 + minor*100 + patch）。
fn version_code() -> u64 {
    let mut parts = env!("CARGO_PKG_VERSION").split('.');
    let major = parts
        .next()
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(0);
    let minor = parts
        .next()
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(0);
    major * 10_000 + minor * 100 + patch
}

fn offline_status() -> Result<Value> {
    let runtime: Value = std::fs::read_to_string(paths::runtime())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    let profile = Profile::load(&RealFs, &paths::profile()).map(|outcome| outcome.value);
    let mode = profile
        .as_ref()
        .map(|profile| profile.thermal.mode.clone())
        .unwrap_or_else(|_| "stock".to_string());
    Ok(json!({
        "sample_age_ms": 0,
        "daemon": {
            "running": false,
            "uptime_s": 0,
            "started_ms": 0,
            "version": env!("CARGO_PKG_VERSION"),
            "version_code": version_code(),
            "pid": 0,
            "mode_safe_boot": std::fs::metadata(paths::safe_mode()).is_ok(),
            "dry_run": false,
            "degraded": ["daemon_down"],
        },
        "thermal": {"mode": mode, "profile_mode": mode, "failsafe_active": false, "zones": []},
        "cpu": {"load_pct": 0.0, "clusters": [], "cores": []},
        "gpu": {"available": false},
        "battery": {},
        "scene": {"foreground_pkg": Value::Null, "active_profile": "*"},
        "screen_on": false,
        "runtime": runtime,
        "limits": {},
        "snapshot": {},
    }))
}

fn offline_probe() -> Result<Value> {
    let zone_map = ZoneMap::load(&RealFs, &paths::zone_map())
        .map(|outcome| outcome.value)
        .unwrap_or_default();
    let mut props = crate::service::ctl::SystemProps;
    let report = crate::platform::probe::probe_shallow(&RealFs, &mut props, &zone_map)?;
    serde_json::to_value(&report)
        .map_err(|err| Error::new(ErrorCode::Internal, format!("序列化失敗：{err}")))
}

fn offline_log(args: &Value) -> Result<Value> {
    let sub = args.get("sub").and_then(Value::as_str).unwrap_or("tail");
    if sub == "export" {
        return Err(Error::new(
            ErrorCode::DaemonDown,
            "匯出日誌需要守護進程運行",
        ));
    }
    let lines = args.get("lines").and_then(Value::as_u64).unwrap_or(200) as usize;
    let tail = log::read_tail(&RealFs, &paths::log_file(), lines.min(5_000))?;
    Ok(json!({"lines": tail, "total_lines": tail.len()}))
}

struct OfflineHook;

impl RestoreHook for OfflineHook {
    fn restore_affinity(&mut self, record: &crate::snapshot::AffinityRecord) -> Result<()> {
        let mask = u64::from_str_radix(&record.orig_mask, 16)
            .map_err(|_| Error::new(ErrorCode::Io, format!("非法 mask：{}", record.orig_mask)))?;
        let cpus = crate::scene::affinity::cpus_from_mask(mask);
        if cpus.is_empty() {
            return Ok(());
        }
        crate::scene::affinity::set_affinity(record.tid, &cpus)
    }

    fn restore_mount(&mut self, record: &crate::snapshot::MountRecord) -> Result<()> {
        crate::util::mount::umount(&record.target)
    }

    fn restore_service(&mut self, name: &str) -> Result<()> {
        let mut props = crate::service::ctl::SystemProps;
        crate::service::ctl::start(&mut props, name).map(|_| ())
    }
}

fn offline_reset() -> Result<Value> {
    let mut snapshot = Snapshot::load_or_create(&RealFs, &paths::snapshot())?;
    let mut hook = OfflineHook;
    let report = snapshot.restore_all(&RealFs, &mut hook)?;
    serde_json::to_value(&report)
        .map_err(|err| Error::new(ErrorCode::Internal, format!("序列化失敗：{err}")))
}

fn offline_safe_mode(args: &Value) -> Result<Value> {
    if args.get("sub").and_then(Value::as_str) == Some("clear") {
        return Err(Error::new(
            ErrorCode::DaemonDown,
            "解除安全模式需要守護進程運行",
        ));
    }
    let guarded = std::fs::read_to_string(paths::safe_mode())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let count = std::fs::read_to_string(paths::boot_guard())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("count").and_then(Value::as_u64))
        .unwrap_or(0);
    Ok(json!({
        "forced": guarded.is_some(),
        "safe_mode": guarded.is_some(),
        "reason": guarded.as_ref().and_then(|value| value.get("reason").cloned()),
        "since_ms": guarded.as_ref().and_then(|value| value.get("since_ms").cloned()),
        "boot_guard_count": count,
        "can_clear": guarded.is_some(),
    }))
}

fn offline_curve(args: &Value) -> Result<Value> {
    if args.get("sub").and_then(Value::as_str) == Some("set") {
        return Err(Error::new(
            ErrorCode::DaemonDown,
            "修改曲線需要守護進程運行",
        ));
    }
    let target = args.get("target").and_then(Value::as_str).unwrap_or("cpu");
    let profile = Profile::load(&RealFs, &paths::profile())?.value;
    match target {
        "gpu" => Ok(json!({
            "target": "gpu",
            "enabled": profile.curves.gpu.enabled,
            "hysteresis_c": profile.curves.gpu.hysteresis_c,
            "stages": profile.curves.gpu.stages,
            "active_stage": 0,
        })),
        "battery" => Ok(json!({
            "target": "battery",
            "enabled": profile.curves.battery.enabled,
            "hysteresis_c": profile.curves.battery.hysteresis_c,
            "stages": profile.curves.battery.stages,
            "active_stage": 0,
        })),
        _ => Ok(json!({
            "target": "cpu",
            "enabled": profile.curves.cpu.enabled,
            "hysteresis_c": profile.curves.cpu.hysteresis_c,
            "stages": profile.curves.cpu.stages,
            "active_stage": 0,
        })),
    }
}

fn offline_failsafe(args: &Value) -> Result<Value> {
    if args.get("sub").and_then(Value::as_str) == Some("set") {
        return Err(Error::new(
            ErrorCode::DaemonDown,
            "修改熔斷等級需要守護進程運行",
        ));
    }
    let profile = Profile::load(&RealFs, &paths::profile())?.value;
    let thresholds = crate::control::failsafe::thresholds(&profile.failsafe);
    Ok(json!({
        "tier": profile.failsafe.tier,
        "thresholds": {
            "cpu_temp_c": thresholds.cpu_c,
            "gpu_temp_c": thresholds.gpu_c,
            "battery_temp_c": thresholds.battery_c,
            "duration_s": thresholds.duration_s,
            "safe_freq_pct": profile.failsafe.safe_freq_pct,
        },
        "state": "idle",
        "cooling_lock_remains_s": 0,
        "bypass_block_remains_s": 0,
        "last_trigger_ms": 0,
    }))
}

fn offline_profile(args: &Value) -> Result<Value> {
    let sub = args.get("sub").and_then(Value::as_str).unwrap_or("list");
    let dir = paths::presets_dir();
    match sub {
        "list" => {
            let mut presets = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let Some(name) = name.strip_suffix(".json") else {
                        continue;
                    };
                    presets.push(json!({"name": name, "updated_ms": 0, "is_current": false}));
                }
            }
            Ok(json!({"presets": presets, "count": presets.len()}))
        }
        "get" => match args.get("name").and_then(Value::as_str) {
            Some(name) if !name.is_empty() => {
                let value = read_json_file(&format!("{dir}/{name}.json"))?;
                Ok(json!({"name": name, "profile": value}))
            }
            _ => {
                let value = read_json_file(&paths::profile())?;
                Ok(json!({"name": "current", "profile": value}))
            }
        },
        _ => Err(Error::new(
            ErrorCode::DaemonDown,
            "此 profile 子指令需要守護進程運行",
        )),
    }
}

fn offline_update(args: &Value) -> Result<Value> {
    let sub = args.get("sub").and_then(Value::as_str).unwrap_or("status");
    if sub != "status" {
        return Err(Error::new(
            ErrorCode::DaemonDown,
            "下載與安裝更新需要守護進程運行",
        ));
    }
    let installer = if command_available("ksud") {
        Value::String("ksud".to_string())
    } else if command_available("apd") {
        Value::String("apd".to_string())
    } else {
        Value::Null
    };
    let downloaded = std::fs::read_dir(paths::update_dir())
        .ok()
        .and_then(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .find(|name| name.ends_with(".zip"))
                .map(|name| format!("{}/{name}", paths::update_dir()))
        });
    Ok(json!({
        "current_version": env!("CARGO_PKG_VERSION"),
        "current_version_code": version_code(),
        "repo_owner": crate::util::validate::UPDATE_REPO_OWNER,
        "repo_name": crate::util::validate::UPDATE_REPO_NAME,
        "backend": {
            "curl": command_available("curl"),
            "wget": command_available("wget"),
            "installer": installer,
        },
        "last_check_ms": 0,
        "downloaded_zip": downloaded,
        "network_allowed": true,
    }))
}

fn command_available(bin: &str) -> bool {
    for flag in ["--version", "--help"] {
        if let Ok(output) = std::process::Command::new(bin).arg(flag).output() {
            if output.status.success() {
                return true;
            }
        }
    }
    false
}

/// 給 `main` 判斷是否為 daemon 模式。
pub fn is_daemon_invocation(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--daemon" || arg == "daemon")
}

/// 取得 daemon 相關旗標（`--dry-run`、`--log-level`、`--foreground`）。
pub fn daemon_flags(args: &[String]) -> (bool, String) {
    let dry_run = args.iter().any(|arg| arg == "--dry-run");
    let mut level = "info".to_string();
    let mut index = 0usize;
    while index < args.len() {
        if args[index] == "--log-level" {
            if let Some(value) = args.get(index + 1) {
                level = value.clone();
            }
        }
        index += 1;
    }
    (dry_run, level)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(rest: &[&str]) -> Tokens {
        let owned: Vec<String> = rest.iter().map(|text| text.to_string()).collect();
        match Tokens::parse(&owned) {
            Ok(tokens) => tokens,
            Err(err) => panic!("{err}"),
        }
    }

    #[test]
    fn builds_lock_cpu_request() {
        let (cmd, args) = match to_request(
            "lock-cpu",
            &tokens(&["4", "2000000", "2600000", "schedutil"]),
        ) {
            Ok(value) => value,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(cmd, "lock-cpu");
        assert_eq!(args["policy"], json!(4));
        assert_eq!(args["governor"], json!("schedutil"));
    }

    #[test]
    fn parses_flags_with_values() {
        let (_, args) = match to_request("log", &tokens(&["tail", "--lines", "50"])) {
            Ok(value) => value,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(args["lines"], json!("50"));

        let (_, export) = match to_request(
            "log",
            &tokens(&[
                "export",
                "--dest",
                "/sdcard/Download/",
                "--hours",
                "24",
                "--overwrite",
            ]),
        ) {
            Ok(value) => value,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(export["dest"], json!("/sdcard/Download/"));
        assert_eq!(export["hours"], json!(24));
        assert_eq!(export["overwrite"], json!(true));
    }

    #[test]
    fn dry_run_wraps_inner_command() {
        let (cmd, args) = match to_request("dry-run", &tokens(&["lock-gpu", "300000", "900000"])) {
            Ok(value) => value,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(cmd, "dry-run");
        assert_eq!(args["cmd"], json!("lock-gpu"));
        assert_eq!(args["args"]["min_khz"], json!(300000));
    }

    #[test]
    fn unknown_command_is_bad_arg() {
        let err = to_request("nope", &Tokens::default()).err();
        assert_eq!(err.map(|err| err.code), Some(ErrorCode::BadArg));
    }

    #[test]
    fn daemon_invocation_detection() {
        assert!(is_daemon_invocation(&["--daemon".to_string()]));
        assert!(is_daemon_invocation(&["daemon".to_string()]));
        assert!(!is_daemon_invocation(&["status".to_string()]));
        let (dry, level) = daemon_flags(&[
            "--daemon".to_string(),
            "--dry-run".to_string(),
            "--log-level".to_string(),
            "debug".to_string(),
        ]);
        assert!(dry);
        assert_eq!(level, "debug");
    }

    #[test]
    fn number_parsing() {
        assert_eq!(number("42").unwrap_or_default(), 42);
        assert_eq!(
            number("x").err().map(|err| err.code),
            Some(ErrorCode::BadArg)
        );
    }
}
