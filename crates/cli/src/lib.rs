use platform_application::task_queries::{TaskListQuery, TaskSortField, TaskSortOrder};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    error::Error,
    fs,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    process::Command as ProcessCommand,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crossterm::terminal::{disable_raw_mode, enable_raw_mode, size};
use futures_util::{SinkExt, StreamExt};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};
use url::Url;
use uuid::Uuid;

type CliResult<T> = Result<T, Box<dyn Error>>;

#[derive(Debug)]
pub struct RemoteCommandExit(pub i32);

impl std::fmt::Display for RemoteCommandExit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "remote command exited with status {}", self.0)
    }
}

impl Error for RemoteCommandExit {}

struct RawTerminalGuard(bool);

impl RawTerminalGuard {
    fn new(enabled: bool) -> CliResult<Self> {
        if enabled {
            enable_raw_mode()?;
        }
        Ok(Self(enabled))
    }
}

impl Drop for RawTerminalGuard {
    fn drop(&mut self) {
        if self.0 {
            let _ = disable_raw_mode();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Info,
    Login,
    Logout,
    Submit {
        cluster: String,
        file: Option<PathBuf>,
        name: Option<String>,
        gpu_count: Option<u32>,
        priority: i16,
        runtime_estimate_ms: Option<u64>,
        resource_name: Option<String>,
        model: Option<String>,
        min_memory_mib: Option<u32>,
        required_labels: BTreeMap<String, String>,
        request_id: Option<Uuid>,
        priority_class_name: Option<String>,
        retry_on_node_failure: bool,
    },
    Status {
        cluster: String,
        task: Uuid,
    },
    TaskList {
        cluster: String,
        query: TaskListQuery,
        json: bool,
    },
    TaskDescribe {
        cluster: String,
        task: Uuid,
        json: bool,
    },
    ApiResources {
        cluster: String,
    },
    Get {
        cluster: String,
        resource: String,
        name: Option<String>,
        namespace: Option<String>,
        all_namespaces: bool,
        label_selector: Option<String>,
        field_selector: Option<String>,
        sort_by: Option<String>,
        output: String,
        watch: bool,
    },
    Top {
        cluster: String,
        resource: String,
        namespace: Option<String>,
        all_namespaces: bool,
        containers: bool,
    },
    Events {
        cluster: String,
        namespace: Option<String>,
        all_namespaces: bool,
        field_selector: Option<String>,
    },
    Describe {
        cluster: String,
        resource: String,
        name: String,
        namespace: Option<String>,
    },
    XRay {
        cluster: String,
        resource: String,
        name: String,
        namespace: Option<String>,
        depth: u8,
    },
    UsedBy {
        cluster: String,
        resource: String,
        name: String,
        namespace: Option<String>,
    },
    Pulses {
        cluster: String,
    },
    CanI {
        cluster: String,
        verb: String,
        resource: String,
        namespace: Option<String>,
        name: Option<String>,
    },
    ListAccessRules {
        cluster: String,
        namespace: Option<String>,
    },
    Logs {
        cluster: String,
        name: String,
        namespace: Option<String>,
        container: Option<String>,
        all_containers: bool,
        previous: bool,
        timestamps: bool,
        tail_lines: Option<u32>,
        follow: bool,
    },
    Remote {
        mode: RemoteCommandMode,
        cluster: String,
        pod: String,
        namespace: Option<String>,
        container: Option<String>,
        command: Vec<String>,
        stdin: bool,
        tty: bool,
    },
    PortForward {
        cluster: String,
        target_kind: String,
        target: String,
        namespace: Option<String>,
        address: IpAddr,
        local_port: u16,
        remote_port: u16,
    },
    Scale {
        cluster: String,
        resource: String,
        name: String,
        namespace: Option<String>,
        replicas: u32,
    },
    Restart {
        cluster: String,
        resource: String,
        name: String,
        namespace: Option<String>,
    },
    Trigger {
        cluster: String,
        resource: String,
        name: String,
        namespace: Option<String>,
    },
    NodeScheduling {
        cluster: String,
        name: String,
        unschedulable: bool,
    },
    DrainNode {
        cluster: String,
        name: String,
        force: bool,
        delete_emptydir_data: bool,
    },
    Apply {
        cluster: String,
        file: PathBuf,
        namespace: Option<String>,
    },
    Edit {
        cluster: String,
        resource: String,
        name: String,
        namespace: Option<String>,
    },
    Copy {
        cluster: String,
        resource: String,
        source: String,
        target: String,
        namespace: Option<String>,
    },
    RolloutHistory {
        cluster: String,
        resource: String,
        name: String,
        namespace: Option<String>,
        revision: Option<u64>,
    },
    RolloutUndo {
        cluster: String,
        resource: String,
        name: String,
        namespace: Option<String>,
        to_revision: Option<u64>,
    },
    Delete {
        cluster: String,
        resource: String,
        names: Vec<String>,
        namespace: Option<String>,
        yes: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteCommandMode {
    Exec,
    Attach,
}

struct ParsedOptions {
    values: BTreeMap<String, String>,
    flags: BTreeSet<String>,
    positional: Vec<String>,
}

fn parse_options(
    args: &[String],
    value_options: &[&str],
    flag_options: &[&str],
    max_positional: usize,
) -> Result<ParsedOptions, String> {
    let mut parsed = ParsedOptions {
        values: BTreeMap::new(),
        flags: BTreeSet::new(),
        positional: Vec::new(),
    };
    let mut index = 0;
    while index < args.len() {
        let name = match args[index].as_str() {
            "-n" => "--namespace",
            "-c" => "--container",
            "-l" => "--selector",
            "-o" => "--output",
            "-A" => "--all-namespaces",
            "-w" => "--watch",
            "-f" => "--follow",
            "-y" => "--yes",
            "--context" => "--cluster",
            other => other,
        };
        if flag_options.contains(&name) {
            if !parsed.flags.insert(name.to_owned()) {
                return Err(format!("参数重复：{name}"));
            }
            index += 1;
            continue;
        }
        if value_options.contains(&name) {
            let value = args
                .get(index + 1)
                .filter(|value| !value.starts_with('-'))
                .ok_or_else(|| format!("参数 {name} 缺少值。"))?;
            if parsed
                .values
                .insert(name.to_owned(), value.to_owned())
                .is_some()
            {
                return Err(format!("参数重复：{name}"));
            }
            index += 2;
            continue;
        }
        if args[index].starts_with('-') {
            return Err(format!("不支持参数 {}。", args[index]));
        }
        parsed.positional.push(args[index].clone());
        if parsed.positional.len() > max_positional {
            return Err("命令的位置参数过多。".into());
        }
        index += 1;
    }
    Ok(parsed)
}

fn parse_remote_command(args: &[String], mode: RemoteCommandMode) -> Result<Command, String> {
    let (options, command) = if mode == RemoteCommandMode::Exec {
        let separator = args
            .iter()
            .position(|argument| argument == "--")
            .ok_or("exec requires `--` before the command.")?;
        let command = args[separator + 1..].to_vec();
        if command.is_empty() {
            return Err("exec requires a command after `--`.".into());
        }
        (&args[..separator], command)
    } else {
        if args.iter().any(|argument| argument == "--") {
            return Err("attach does not accept a command; use exec for a new process.".into());
        }
        (args, Vec::new())
    };
    let parsed = parse_options(
        options,
        &["--cluster", "--namespace", "--container"],
        &["--stdin", "--tty"],
        1,
    )?;
    if parsed.positional.len() != 1 {
        return Err(format!(
            "{} requires one POD_NAME.",
            if mode == RemoteCommandMode::Exec {
                "exec"
            } else {
                "attach"
            }
        ));
    }
    let stdin = parsed.flags.contains("--stdin");
    let tty = parsed.flags.contains("--tty");
    if tty && !stdin {
        return Err("--tty requires --stdin.".into());
    }
    let cluster = parsed
        .values
        .get("--cluster")
        .cloned()
        .ok_or("missing required argument --cluster")?;
    Ok(Command::Remote {
        mode,
        cluster,
        pod: parsed.positional[0].clone(),
        namespace: parsed.values.get("--namespace").cloned(),
        container: parsed.values.get("--container").cloned(),
        command,
        stdin,
        tty,
    })
}

fn parse_port_mapping(value: &str) -> Result<(u16, u16), String> {
    let (local, remote) = match value.split_once(':') {
        Some((local, remote)) if !remote.contains(':') => (Some(local), remote),
        Some(_) => return Err("端口映射格式必须是 LOCAL_PORT:REMOTE_PORT。".into()),
        None => (None, value),
    };
    let remote = remote
        .parse::<u16>()
        .map_err(|_| "远端端口必须是 1 到 65535 的整数。")?;
    if remote == 0 {
        return Err("远端端口必须是 1 到 65535 的整数。".into());
    }
    let local = match local {
        Some("") => 0,
        Some(value) => value
            .parse::<u16>()
            .map_err(|_| "本地端口必须是 0 到 65535 的整数。")?,
        None => remote,
    };
    Ok((local, remote))
}

fn parse_tasks_command(args: &[String]) -> Result<Command, String> {
    let subcommand = args.get(1).map(String::as_str).unwrap_or("");
    match subcommand {
        "list" => {
            let parsed = parse_options(
                &args[2..],
                &[
                    "--cluster",
                    "--status",
                    "--name",
                    "--node-id",
                    "--resource-name",
                    "--model",
                    "--created-after",
                    "--created-before",
                    "--sort",
                    "--order",
                    "--limit",
                    "--cursor",
                ],
                &["--json"],
                0,
            )?;
            if !parsed.positional.is_empty() {
                return Err("tasks list does not accept positional arguments.".into());
            }
            let cluster = parsed
                .values
                .get("--cluster")
                .cloned()
                .ok_or("缺少必需参数 --cluster。")?;
            let status = parsed
                .values
                .get("--status")
                .map(|value| value.to_ascii_uppercase());
            if status.as_deref().is_some_and(|value| {
                !matches!(
                    value,
                    "QUEUED"
                        | "RUNNING"
                        | "COMPLETED"
                        | "CANCELED"
                        | "FAILED"
                        | "CANCELING"
                        | "UNKNOWN"
                        | "UNCONFIRMED"
                )
            }) {
                return Err("--status 是未知任务状态。".into());
            }
            for option in ["--name", "--node-id", "--resource-name", "--model"] {
                if parsed
                    .values
                    .get(option)
                    .is_some_and(|value| value.trim().is_empty() || value.len() > 256)
                {
                    return Err(format!("{option} 不能为空且最多 256 字节。"));
                }
            }
            let parse_time = |option: &str| -> Result<Option<i64>, String> {
                parsed
                    .values
                    .get(option)
                    .map(|value| {
                        chrono::DateTime::parse_from_rfc3339(value)
                            .map(|time| time.timestamp_millis())
                            .map_err(|_| format!("{option} 必须是 RFC3339 时间。"))
                    })
                    .transpose()
            };
            let created_after_ms = parse_time("--created-after")?;
            let created_before_ms = parse_time("--created-before")?;
            if created_after_ms
                .zip(created_before_ms)
                .is_some_and(|(after, before)| after > before)
            {
                return Err("--created-after 必须早于或等于 --created-before。".into());
            }
            let sort = TaskSortField::parse(
                parsed
                    .values
                    .get("--sort")
                    .map(String::as_str)
                    .unwrap_or("created_at"),
            )
            .ok_or("--sort 仅支持 created_at、priority、gpu_count、status、name。")?;
            let order = TaskSortOrder::parse(
                parsed
                    .values
                    .get("--order")
                    .map(String::as_str)
                    .unwrap_or("desc"),
            )
            .ok_or("--order 仅支持 asc 或 desc。")?;
            let limit = parsed
                .values
                .get("--limit")
                .map(|value| {
                    value
                        .parse::<u16>()
                        .map_err(|_| "--limit 必须是 1 到 100。".to_owned())
                })
                .transpose()?
                .unwrap_or(50);
            if !(1..=100).contains(&limit) {
                return Err("--limit 必须是 1 到 100。".into());
            }
            let query = TaskListQuery {
                status,
                name: parsed.values.get("--name").cloned(),
                node_id: parsed.values.get("--node-id").cloned(),
                resource_name: parsed.values.get("--resource-name").cloned(),
                model: parsed.values.get("--model").cloned(),
                created_after_ms,
                created_before_ms,
                sort,
                order,
                limit,
                cursor: parsed.values.get("--cursor").cloned(),
            };
            query
                .decode_cursor()
                .map_err(|_| "--cursor 与当前过滤条件或排序不匹配。")?;
            Ok(Command::TaskList {
                cluster,
                query,
                json: parsed.flags.contains("--json"),
            })
        }
        "describe" => {
            let parsed = parse_options(&args[2..], &["--cluster"], &["--json"], 1)?;
            if parsed.positional.len() != 1 {
                return Err("tasks describe 需要一个 TASK_ID。".into());
            }
            let task =
                Uuid::parse_str(&parsed.positional[0]).map_err(|_| "TASK_ID 必须是 UUID。")?;
            let cluster = parsed
                .values
                .get("--cluster")
                .cloned()
                .ok_or("缺少必需参数 --cluster。")?;
            Ok(Command::TaskDescribe {
                cluster,
                task,
                json: parsed.flags.contains("--json"),
            })
        }
        _ => Err("tasks 需要 list 或 describe 子命令。".into()),
    }
}

fn parse_args<I, S>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args = args
        .into_iter()
        .map(|value| value.as_ref().to_owned())
        .collect::<Vec<_>>();
    let Some(command) = args.first().map(String::as_str) else {
        return Ok(Command::Help);
    };
    if matches!(command, "--help" | "-h" | "help") {
        return Ok(Command::Help);
    }
    if matches!(command, "--version" | "version") {
        return if args.len() == 1 {
            Ok(Command::Version)
        } else {
            Err("version does not accept arguments.".into())
        };
    }
    if command == "info" {
        return if args.len() == 1 {
            Ok(Command::Info)
        } else {
            Err("info does not accept arguments.".into())
        };
    }
    if command == "login" {
        return Ok(Command::Login);
    }
    if command == "logout" {
        return Ok(Command::Logout);
    }
    if command == "exec" {
        return parse_remote_command(&args[1..], RemoteCommandMode::Exec);
    }
    if command == "attach" {
        return parse_remote_command(&args[1..], RemoteCommandMode::Attach);
    }
    if command == "tasks" {
        return parse_tasks_command(&args);
    }
    if command == "top" {
        let parsed = parse_options(
            &args[1..],
            &["--cluster", "--namespace"],
            &["--all-namespaces", "--containers"],
            1,
        )?;
        if parsed.positional.len() != 1 {
            return Err("top 需要 nodes 或 pods 作为资源类型。".into());
        }
        let resource = match parsed.positional[0].as_str() {
            "node" | "nodes" => "nodes",
            "pod" | "pods" => "pods",
            _ => return Err("top 只支持 nodes 或 pods。".into()),
        };
        let namespace = parsed.values.get("--namespace").cloned();
        let all_namespaces = parsed.flags.contains("--all-namespaces");
        let containers = parsed.flags.contains("--containers");
        if resource == "nodes" && (namespace.is_some() || all_namespaces || containers) {
            return Err("nodes 指标不接受 namespace、all-namespaces 或 containers 参数。".into());
        }
        if all_namespaces && namespace.is_some() {
            return Err("--namespace 与 --all-namespaces 不能同时使用。".into());
        }
        return Ok(Command::Top {
            cluster: parsed
                .values
                .get("--cluster")
                .cloned()
                .ok_or("缺少必需参数 --cluster。")?,
            resource: resource.to_owned(),
            namespace,
            all_namespaces,
            containers,
        });
    }
    if command == "port-forward" {
        let parsed = parse_options(
            &args[1..],
            &["--cluster", "--namespace", "--address"],
            &[],
            2,
        )?;
        if parsed.positional.len() != 2 {
            return Err("port-forward 需要 TARGET 和 LOCAL_PORT:REMOTE_PORT 两个参数。".into());
        }
        let (target_kind, target) = match parsed.positional[0].split_once('/') {
            Some(("pod", name)) => ("pods", name),
            Some(("service", name)) => ("services", name),
            Some(("deployment" | "deploy", name)) => ("deployments", name),
            Some(("statefulset" | "sts", name)) => ("statefulsets", name),
            Some(("daemonset" | "ds", name)) => ("daemonsets", name),
            Some(("replicaset" | "rs", name)) => ("replicasets", name),
            Some(_) => return Err("port-forward 支持 pod、service、deployment、statefulset、daemonset 和 replicaset 目标。".into()),
            None => ("pods", parsed.positional[0].as_str()),
        };
        if target.is_empty() || target.contains('/') {
            return Err("port-forward 需要有效的 Kubernetes 对象名称。".into());
        }
        let (local_port, remote_port) = parse_port_mapping(&parsed.positional[1])?;
        let address = parsed
            .values
            .get("--address")
            .map(String::as_str)
            .unwrap_or("127.0.0.1")
            .parse::<IpAddr>()
            .map_err(|_| "--address 必须是 IP 地址。")?;
        return Ok(Command::PortForward {
            cluster: parsed
                .values
                .get("--cluster")
                .cloned()
                .ok_or("缺少必需参数 --cluster。")?,
            target_kind: target_kind.to_owned(),
            target: target.to_owned(),
            namespace: parsed.values.get("--namespace").cloned(),
            address,
            local_port,
            remote_port,
        });
    }
    if command == "rollout" {
        let subcommand = args.get(1).map(String::as_str).unwrap_or("");
        let (value_options, command_kind) = match subcommand {
            "history" => (&["--cluster", "--namespace", "--revision"][..], true),
            "undo" => (&["--cluster", "--namespace", "--to-revision"][..], false),
            _ => return Err("rollout 需要 history 或 undo 子命令。".into()),
        };
        let parsed = parse_options(&args[2..], value_options, &[], 2)?;
        if parsed.positional.len() != 2 {
            return Err("rollout history/undo 需要 RESOURCE 和 NAME 两个位置参数。".into());
        }
        let cluster = parsed
            .values
            .get("--cluster")
            .cloned()
            .ok_or("缺少必需参数 --cluster。")?;
        let revision_option = if command_kind {
            "--revision"
        } else {
            "--to-revision"
        };
        let revision = parsed
            .values
            .get(revision_option)
            .map(|value| {
                value
                    .parse::<u64>()
                    .map_err(|_| format!("{revision_option} 必须是非负整数。"))
            })
            .transpose()?;
        if command_kind && revision == Some(0) {
            return Err("rollout history --revision 必须大于 0。".into());
        }
        let common = (
            cluster,
            parsed.positional[0].clone(),
            parsed.positional[1].clone(),
            parsed.values.get("--namespace").cloned(),
        );
        return if command_kind {
            Ok(Command::RolloutHistory {
                cluster: common.0,
                resource: common.1,
                name: common.2,
                namespace: common.3,
                revision,
            })
        } else {
            Ok(Command::RolloutUndo {
                cluster: common.0,
                resource: common.1,
                name: common.2,
                namespace: common.3,
                to_revision: revision,
            })
        };
    }
    if command == "auth" {
        if args.get(1).map(String::as_str) != Some("can-i") {
            return Err("auth 需要 can-i 子命令。".into());
        }
        let parsed = parse_options(
            &args[2..],
            &["--cluster", "--namespace", "--name"],
            &["--list"],
            2,
        )?;
        let cluster = parsed
            .values
            .get("--cluster")
            .cloned()
            .ok_or("缺少必需参数 --cluster。")?;
        if parsed.flags.contains("--list") {
            if !parsed.positional.is_empty() || parsed.values.contains_key("--name") {
                return Err("auth can-i --list 不接受 VERB、RESOURCE 或 --name。".into());
            }
            return Ok(Command::ListAccessRules {
                cluster,
                namespace: parsed.values.get("--namespace").cloned(),
            });
        }
        if parsed.positional.len() != 2 {
            return Err("auth can-i 需要 VERB 和 RESOURCE 两个位置参数。".into());
        }
        let verb = parsed.positional[0].to_ascii_lowercase();
        if verb.is_empty()
            || !verb
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
        {
            return Err("VERB 只能包含小写字母和连字符。".into());
        }
        let resource = parsed.positional[1].to_ascii_lowercase();
        if resource.is_empty() || resource.split('/').count() > 2 {
            return Err("RESOURCE 必须是资源名或 resource/subresource。".into());
        }
        let mut resource_parts = resource.split('/');
        let primary = resource_parts.next().unwrap_or_default();
        let subresource = resource_parts.next();
        if primary.is_empty()
            || !primary
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            || subresource.is_some_and(|part| {
                part.is_empty()
                    || !part.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            })
        {
            return Err("RESOURCE 必须是有效的 Kubernetes 资源名。".into());
        }
        return Ok(Command::CanI {
            cluster,
            verb,
            resource,
            namespace: parsed.values.get("--namespace").cloned(),
            name: parsed.values.get("--name").cloned(),
        });
    }
    let (value_options, flag_options, max_positional): (&[&str], &[&str], usize) = match command {
        "submit" => (
            &[
                "--cluster",
                "--file",
                "--name",
                "--gpu-count",
                "--priority",
                "--runtime-estimate-ms",
                "--resource-name",
                "--model",
                "--min-memory-mib",
                "--node-selector",
                "--request-id",
                "--priority-class",
            ],
            &["--retry-on-node-failure"],
            0,
        ),
        "status" => (&["--cluster", "--task"], &[], 0),
        "api-resources" => (&["--cluster"], &[], 0),
        "events" => (
            &["--cluster", "--namespace", "--field-selector"],
            &["--all-namespaces"],
            0,
        ),
        "describe" => (&["--cluster", "--namespace"], &[], 2),
        "xray" => (&["--cluster", "--namespace", "--depth"], &[], 2),
        "used-by" => (&["--cluster", "--namespace"], &[], 2),
        "pulses" => (&["--cluster"], &[], 0),
        "logs" => (
            &["--cluster", "--namespace", "--container", "--tail"],
            &["--all-containers", "--previous", "--timestamps", "--follow"],
            1,
        ),
        "scale" => (&["--cluster", "--namespace", "--replicas"], &[], 2),
        "restart" => (&["--cluster", "--namespace"], &[], 2),
        "trigger" => (&["--cluster", "--namespace"], &[], 2),
        "cordon" | "uncordon" => (&["--cluster"], &[], 1),
        "drain" => (&["--cluster"], &["--force", "--delete-emptydir-data"], 1),
        "apply" => (&["--cluster", "--file", "--namespace"], &[], 0),
        "edit" => (&["--cluster", "--namespace"], &[], 2),
        "copy" => (&["--cluster", "--namespace"], &[], 3),
        "delete" => (&["--cluster", "--namespace"], &["--yes"], 64),
        "get" => (
            &[
                "--cluster",
                "--namespace",
                "--selector",
                "--field-selector",
                "--sort-by",
                "--output",
            ],
            &["--all-namespaces", "--watch"],
            2,
        ),
        _ => return Err("未知命令。运行 `mini-ai help` 查看用法。".into()),
    };
    let parsed = parse_options(&args[1..], value_options, flag_options, max_positional)?;
    let values = parsed.values;
    let required = |name: &str| {
        values
            .get(name)
            .cloned()
            .ok_or_else(|| format!("缺少必需参数 {name}。"))
    };
    match command {
        "submit" => {
            let request_id = values
                .get("--request-id")
                .map(|value| Uuid::parse_str(value).map_err(|_| "--request-id 必须是 UUID。"))
                .transpose()?;
            let file = values.get("--file").map(PathBuf::from);
            let name = values.get("--name").cloned();
            let gpu_count = values
                .get("--gpu-count")
                .map(|value| {
                    value
                        .parse::<u32>()
                        .ok()
                        .filter(|count| *count > 0)
                        .ok_or("--gpu-count 必须是正整数。")
                })
                .transpose()?;
            let priority = values
                .get("--priority")
                .map(|value| {
                    value
                        .parse::<i16>()
                        .map_err(|_| "--priority 必须是 -100 到 100 之间的整数。")
                })
                .transpose()?
                .unwrap_or(0);
            if !(-100..=100).contains(&priority) {
                return Err("--priority 必须是 -100 到 100 之间的整数。".into());
            }
            let priority_class_name = values.get("--priority-class").cloned();
            let runtime_estimate_ms = values
                .get("--runtime-estimate-ms")
                .map(|value| {
                    value
                        .parse::<u64>()
                        .ok()
                        .filter(|duration| (1..=2_147_483_647).contains(duration))
                        .ok_or("--runtime-estimate-ms 必须是 1 到 2147483647 之间的整数。")
                })
                .transpose()?;
            let retry_on_node_failure = parsed.flags.contains("--retry-on-node-failure");
            let resource_name = values.get("--resource-name").cloned();
            let model = values.get("--model").cloned();
            let min_memory_mib = values
                .get("--min-memory-mib")
                .map(|value| {
                    value
                        .parse::<u32>()
                        .ok()
                        .filter(|memory| *memory > 0)
                        .ok_or("--min-memory-mib 必须是正整数。")
                })
                .transpose()?;
            let required_labels = values
                .get("--node-selector")
                .map(|selectors| parse_node_selector(selectors))
                .transpose()?
                .unwrap_or_default();
            let has_form_fields = name.is_some() || gpu_count.is_some();
            match (
                file.is_some(),
                has_form_fields,
                name.is_some(),
                gpu_count.is_some(),
            ) {
                (true, false, false, false) => {
                    if retry_on_node_failure
                        || values.contains_key("--priority")
                        || resource_name.is_some()
                        || model.is_some()
                        || min_memory_mib.is_some()
                        || !required_labels.is_empty()
                        || runtime_estimate_ms.is_some()
                    {
                        return Err(
                            "资源约束和 --priority 仅用于模拟表单任务；YAML 用 --priority-class 和清单自身的调度约束。".into(),
                        );
                    }
                }
                (false, true, true, true) if priority_class_name.is_none() => {}
                (false, true, false, true) => {
                    return Err("模拟提交必须同时提供 --name 和 --gpu-count。".into());
                }
                (false, true, true, false) => {
                    return Err("模拟提交必须同时提供 --name 和 --gpu-count。".into());
                }
                (false, false, false, false) => {
                    return Err("submit 需要 --file，或同时提供 --name 和 --gpu-count。".into());
                }
                _ => {
                    return Err(
                        "YAML 和模拟表单参数不能同时使用；--priority-class 只用于 YAML。".into(),
                    );
                }
            }
            Ok(Command::Submit {
                cluster: required("--cluster")?,
                file,
                name,
                gpu_count,
                priority,
                runtime_estimate_ms,
                resource_name,
                model,
                min_memory_mib,
                required_labels,
                request_id,
                priority_class_name,
                retry_on_node_failure,
            })
        }
        "status" => {
            let task = Uuid::parse_str(&required("--task")?).map_err(|_| "--task 必须是 UUID。")?;
            Ok(Command::Status {
                cluster: required("--cluster")?,
                task,
            })
        }
        "api-resources" => Ok(Command::ApiResources {
            cluster: required("--cluster")?,
        }),
        "get" => {
            if parsed.positional.is_empty() {
                return Err("get 需要 RESOURCE 参数。".into());
            }
            let namespace = values.get("--namespace").cloned();
            let all_namespaces = parsed.flags.contains("--all-namespaces");
            if all_namespaces && namespace.is_some() {
                return Err("--namespace 与 --all-namespaces 不能同时使用。".into());
            }
            let output = values
                .get("--output")
                .cloned()
                .unwrap_or_else(|| "table".into());
            if !matches!(output.as_str(), "table" | "wide" | "json" | "yaml") {
                return Err("--output 只支持 table、wide、json 或 yaml。".into());
            }
            if parsed.flags.contains("--watch") && parsed.positional.len() > 1 {
                return Err("--watch 仅支持资源列表查询，不能与 NAME 同时使用。".into());
            }
            Ok(Command::Get {
                cluster: required("--cluster")?,
                resource: parsed.positional[0].clone(),
                name: parsed.positional.get(1).cloned(),
                namespace,
                all_namespaces,
                label_selector: values.get("--selector").cloned(),
                field_selector: values.get("--field-selector").cloned(),
                sort_by: values.get("--sort-by").cloned(),
                output,
                watch: parsed.flags.contains("--watch"),
            })
        }
        "apply" => Ok(Command::Apply {
            cluster: required("--cluster")?,
            file: PathBuf::from(required("--file")?),
            namespace: values.get("--namespace").cloned(),
        }),
        "edit" => {
            if parsed.positional.len() != 2 {
                return Err("edit 需要 RESOURCE 和 NAME 两个位置参数。".into());
            }
            Ok(Command::Edit {
                cluster: required("--cluster")?,
                resource: parsed.positional[0].clone(),
                name: parsed.positional[1].clone(),
                namespace: values.get("--namespace").cloned(),
            })
        }
        "copy" => {
            if parsed.positional.len() != 3 {
                return Err("copy 需要 RESOURCE、SOURCE_NAME 和 NEW_NAME 三个位置参数。".into());
            }
            Ok(Command::Copy {
                cluster: required("--cluster")?,
                resource: parsed.positional[0].clone(),
                source: parsed.positional[1].clone(),
                target: parsed.positional[2].clone(),
                namespace: values.get("--namespace").cloned(),
            })
        }
        "events" => {
            let namespace = values.get("--namespace").cloned();
            let all_namespaces = parsed.flags.contains("--all-namespaces");
            if all_namespaces && namespace.is_some() {
                return Err("--namespace 与 --all-namespaces 不能同时使用。".into());
            }
            Ok(Command::Events {
                cluster: required("--cluster")?,
                namespace,
                all_namespaces,
                field_selector: values.get("--field-selector").cloned(),
            })
        }
        "describe" => {
            if parsed.positional.len() != 2 {
                return Err("describe 需要 RESOURCE 和 NAME 两个位置参数。".into());
            }
            Ok(Command::Describe {
                cluster: required("--cluster")?,
                resource: parsed.positional[0].clone(),
                name: parsed.positional[1].clone(),
                namespace: values.get("--namespace").cloned(),
            })
        }
        "xray" => {
            if parsed.positional.len() != 2 {
                return Err("xray 需要 RESOURCE 和 NAME 两个位置参数。".into());
            }
            let depth = values
                .get("--depth")
                .map(|value| {
                    value
                        .parse::<u8>()
                        .map_err(|_| "--depth 必须是 1 到 4 的整数。")
                })
                .transpose()?
                .unwrap_or(3);
            if !(1..=4).contains(&depth) {
                return Err("--depth 必须是 1 到 4 的整数。".into());
            }
            Ok(Command::XRay {
                cluster: required("--cluster")?,
                resource: parsed.positional[0].clone(),
                name: parsed.positional[1].clone(),
                namespace: values.get("--namespace").cloned(),
                depth,
            })
        }
        "used-by" => {
            if parsed.positional.len() != 2 {
                return Err("used-by 需要 RESOURCE 和 NAME 两个位置参数。".into());
            }
            Ok(Command::UsedBy {
                cluster: required("--cluster")?,
                resource: parsed.positional[0].clone(),
                name: parsed.positional[1].clone(),
                namespace: values.get("--namespace").cloned(),
            })
        }
        "pulses" => Ok(Command::Pulses {
            cluster: required("--cluster")?,
        }),
        "logs" => {
            if parsed.positional.len() != 1 {
                return Err("logs 需要 POD_NAME 参数。".into());
            }
            let tail_lines = values
                .get("--tail")
                .map(|value| {
                    value
                        .parse::<u32>()
                        .map_err(|_| "--tail 必须是 1 到 10000 的整数。")
                })
                .transpose()?;
            if tail_lines.is_some_and(|value| value == 0 || value > 10_000) {
                return Err("--tail 必须是 1 到 10000 的整数。".into());
            }
            if parsed.flags.contains("--previous") && parsed.flags.contains("--follow") {
                return Err("--previous cannot be combined with --follow.".into());
            }
            let all_containers = parsed.flags.contains("--all-containers");
            if all_containers && values.contains_key("--container") {
                return Err("--all-containers cannot be combined with --container.".into());
            }
            Ok(Command::Logs {
                cluster: required("--cluster")?,
                name: parsed.positional[0].clone(),
                namespace: values.get("--namespace").cloned(),
                container: values.get("--container").cloned(),
                all_containers,
                previous: parsed.flags.contains("--previous"),
                timestamps: parsed.flags.contains("--timestamps"),
                tail_lines,
                follow: parsed.flags.contains("--follow"),
            })
        }
        "scale" => {
            if parsed.positional.len() != 2 {
                return Err("scale 需要 RESOURCE 和 NAME 两个位置参数。".into());
            }
            let replicas = required("--replicas")?
                .parse::<u32>()
                .map_err(|_| "--replicas 必须是 0 到 10000 的整数。")?;
            if replicas > 10_000 {
                return Err("--replicas 必须是 0 到 10000 的整数。".into());
            }
            Ok(Command::Scale {
                cluster: required("--cluster")?,
                resource: parsed.positional[0].clone(),
                name: parsed.positional[1].clone(),
                namespace: values.get("--namespace").cloned(),
                replicas,
            })
        }
        "restart" => {
            if parsed.positional.len() != 2 {
                return Err("restart 需要 RESOURCE 和 NAME 两个位置参数。".into());
            }
            Ok(Command::Restart {
                cluster: required("--cluster")?,
                resource: parsed.positional[0].clone(),
                name: parsed.positional[1].clone(),
                namespace: values.get("--namespace").cloned(),
            })
        }
        "trigger" => {
            if parsed.positional.len() != 2 {
                return Err("trigger 需要 RESOURCE 和 NAME 两个位置参数。".into());
            }
            Ok(Command::Trigger {
                cluster: required("--cluster")?,
                resource: parsed.positional[0].clone(),
                name: parsed.positional[1].clone(),
                namespace: values.get("--namespace").cloned(),
            })
        }
        "cordon" | "uncordon" => {
            if parsed.positional.len() != 1 {
                return Err(format!("{command} 需要一个 NODE 参数。"));
            }
            Ok(Command::NodeScheduling {
                cluster: required("--cluster")?,
                name: parsed.positional[0].clone(),
                unschedulable: command == "cordon",
            })
        }
        "drain" => {
            if parsed.positional.len() != 1 {
                return Err("drain 需要一个 NODE 参数。".into());
            }
            Ok(Command::DrainNode {
                cluster: required("--cluster")?,
                name: parsed.positional[0].clone(),
                force: parsed.flags.contains("--force"),
                delete_emptydir_data: parsed.flags.contains("--delete-emptydir-data"),
            })
        }
        "delete" => {
            if parsed.positional.len() < 2 {
                return Err("delete 需要 RESOURCE 和至少一个 NAME 参数。".into());
            }
            Ok(Command::Delete {
                cluster: required("--cluster")?,
                resource: parsed.positional[0].clone(),
                names: parsed.positional[1..].to_vec(),
                namespace: values.get("--namespace").cloned(),
                yes: parsed.flags.contains("--yes"),
            })
        }
        _ => unreachable!("command was validated before parsing options"),
    }
}

fn parse_node_selector(input: &str) -> Result<BTreeMap<String, String>, String> {
    let mut labels = BTreeMap::new();
    for selector in input.split(',') {
        let (key, value) = selector
            .split_once('=')
            .ok_or("--node-selector 使用 key=value,key2=value2 格式。")?;
        let key = key.trim();
        let value = value.trim();
        if key.is_empty()
            || value.is_empty()
            || labels.insert(key.to_owned(), value.to_owned()).is_some()
        {
            return Err("--node-selector 不能包含空值或重复标签。".into());
        }
    }
    Ok(labels)
}

pub async fn run(args: impl IntoIterator<Item = String>) -> CliResult<()> {
    match parse_args(args).map_err(cli_error)? {
        Command::Help => {
            print_help();
            Ok(())
        }
        Command::Version => {
            println!("mini-ai {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Info => {
            print_cli_info();
            Ok(())
        }
        Command::Login => auth::login().await,
        Command::Logout => auth::logout(),
        Command::Submit {
            cluster,
            file,
            name,
            gpu_count,
            priority,
            runtime_estimate_ms,
            resource_name,
            model,
            min_memory_mib,
            required_labels,
            request_id,
            priority_class_name,
            retry_on_node_failure,
        } => {
            let request_id = request_id.unwrap_or_else(Uuid::new_v4);
            println!("request_id: {request_id}");
            std::io::Write::flush(&mut std::io::stdout())?;
            let client = api_client().await?;
            let task = if let Some(file) = file {
                let manifest = fs::read_to_string(file)?;
                client
                    .submit_yaml(
                        &cluster,
                        &manifest,
                        request_id,
                        priority_class_name.as_deref(),
                    )
                    .await?
            } else {
                client
                    .submit_simulated(
                        &cluster,
                        SimulationSubmission {
                            name: name.as_deref().unwrap_or_default(),
                            gpu_count: gpu_count.unwrap_or_default(),
                            priority,
                            runtime_estimate_ms,
                            resource_name,
                            model,
                            min_memory_mib,
                            required_labels,
                            retry_on_node_failure,
                        },
                        request_id,
                    )
                    .await?
            };
            print_task(&task);
            Ok(())
        }
        Command::Status { cluster, task } => {
            let client = api_client().await?;
            let task = client.task_status(&cluster, task).await?;
            print_task(&task);
            Ok(())
        }
        Command::TaskList {
            cluster,
            query,
            json,
        } => {
            let client = api_client().await?;
            let (value, tasks, next_cursor) = client.list_tasks(&cluster, &query).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!("NAME\tSTATUS\tGPU\tNODE\tID");
                for task in tasks {
                    println!(
                        "{}\t{}\t{}\t{}\t{}",
                        task.name,
                        task.status,
                        task.gpu_count,
                        task.current_node.as_deref().unwrap_or("—"),
                        task.id
                    );
                }
                if let Some(cursor) = next_cursor {
                    println!("next_cursor: {cursor}");
                }
            }
            Ok(())
        }
        Command::TaskDescribe {
            cluster,
            task,
            json,
        } => {
            let client = api_client().await?;
            let detail = client.task_detail(&cluster, task).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&detail)?);
            } else {
                let task: Task = serde_json::from_value(
                    detail
                        .get("task")
                        .cloned()
                        .ok_or("任务详情响应缺少 task 字段。")?,
                )?;
                print_task(&task);
                println!("attempts:");
                for attempt in detail
                    .get("attempts")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    println!(
                        "  #{} {} node={} started_at_ms={} ended_at_ms={}",
                        attempt["attempt"],
                        attempt["status"].as_str().unwrap_or("UNKNOWN"),
                        attempt["node_id"].as_str().unwrap_or("—"),
                        attempt["started_at_ms"],
                        attempt["ended_at_ms"]
                            .as_i64()
                            .map_or_else(|| "running".to_owned(), |value| value.to_string())
                    );
                }
                println!("transitions:");
                for transition in detail
                    .get("transitions")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    println!(
                        "  {} -> {} at {}",
                        transition["from_status"].as_str().unwrap_or("(initial)"),
                        transition["to_status"].as_str().unwrap_or("UNKNOWN"),
                        transition["changed_at_ms"]
                    );
                }
                if let Some(kube) = detail.get("kubernetes") {
                    println!("kubernetes_uid: {}", kube["uid"].as_str().unwrap_or("—"));
                    println!(
                        "kubernetes_generation: {}",
                        kube["generation"]
                            .as_i64()
                            .map_or_else(|| "—".into(), |value| value.to_string())
                    );
                }
            }
            Ok(())
        }
        Command::ApiResources { cluster } => {
            let client = api_client().await?;
            print_api_resources(&client.api_resources(&cluster).await?);
            Ok(())
        }
        Command::Get {
            cluster,
            resource,
            name,
            namespace,
            all_namespaces,
            label_selector,
            field_selector,
            sort_by,
            output,
            watch,
        } => {
            let client = api_client().await?;
            let resources = client.api_resources(&cluster).await?;
            let definition = find_resource(&resources, &resource)?;
            let namespace = if definition.namespaced && !all_namespaces {
                Some(match namespace {
                    Some(value) => value,
                    None => client
                        .default_namespace(&cluster)
                        .await?
                        .ok_or("Cluster has no configured default namespace; pass --namespace.")?,
                })
            } else {
                None
            };
            let columns = select_resource_columns(&definition.columns, namespace.as_deref());
            if sort_by.is_some() && name.is_some() {
                return Err("--sort-by 只支持资源列表查询，不能与 NAME 同用。".into());
            }
            if let Some(name) = name {
                if definition.namespaced && all_namespaces {
                    let field_selector = format!("metadata.name={name}");
                    let items = client
                        .list_resources(
                            &cluster,
                            &definition,
                            None,
                            label_selector.as_deref(),
                            Some(&field_selector),
                        )
                        .await?;
                    let items = items
                        .into_iter()
                        .filter(|item| item["metadata"]["name"] == name)
                        .collect::<Vec<_>>();
                    if items.len() > 1 {
                        return Err(format!(
                            "`{name}` exists in multiple namespaces; specify --namespace."
                        )
                        .into());
                    }
                    let item = items.first().ok_or_else(|| {
                        format!("{}/{} was not found.", definition.resource, name)
                    })?;
                    print_resource_with_columns(item, &output, &columns)?;
                } else {
                    let item = client
                        .get_resource(&cluster, &definition, namespace.as_deref(), &name)
                        .await?;
                    print_resource_with_columns(&item, &output, &columns)?;
                }
                return Ok(());
            }
            if watch {
                if sort_by.is_some() {
                    return Err("--sort-by 只支持一次性 get 查询，不能与 --watch 同用。".into());
                }
                if !definition.verbs.iter().any(|verb| verb == "watch") {
                    return Err(format!(
                        "{} does not allow watch in this cluster.",
                        definition.resource
                    )
                    .into());
                }
                let snapshot = client
                    .list_resources_snapshot(
                        &cluster,
                        &definition,
                        namespace.as_deref(),
                        label_selector.as_deref(),
                        field_selector.as_deref(),
                    )
                    .await?;
                print_resources_with_columns(&snapshot.items, &output, &columns)?;
                let response = client
                    .watch_resources(
                        &cluster,
                        &definition,
                        namespace.as_deref(),
                        label_selector.as_deref(),
                        field_selector.as_deref(),
                        snapshot.resource_version.as_deref(),
                    )
                    .await?;
                let mut cursor = snapshot.resource_version;
                let mut response = Some(response);
                loop {
                    if let Some(current) = response.take() {
                        cursor = watch_resource_stream(current, &output, &columns)
                            .await?
                            .or(cursor);
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    response = Some(
                        client
                            .watch_resources(
                                &cluster,
                                &definition,
                                namespace.as_deref(),
                                label_selector.as_deref(),
                                field_selector.as_deref(),
                                cursor.as_deref(),
                            )
                            .await?,
                    );
                }
            } else {
                let mut items = client
                    .list_resources(
                        &cluster,
                        &definition,
                        namespace.as_deref(),
                        label_selector.as_deref(),
                        field_selector.as_deref(),
                    )
                    .await?;
                if let Some(path) = sort_by.as_deref() {
                    items = sort_resources(items, path)?;
                }
                print_resources_with_columns(&items, &output, &columns)?;
            }
            Ok(())
        }
        Command::Top {
            cluster,
            resource,
            namespace,
            all_namespaces,
            containers,
        } => {
            let client = api_client().await?;
            let resources = client.api_resources(&cluster).await?;
            let definition = resources
                .iter()
                .find(|entry| entry.group == "metrics.k8s.io" && entry.resource == resource)
                .ok_or("metrics.k8s.io is unavailable; install or enable Metrics Server and grant list access.")?;
            if !definition.verbs.iter().any(|verb| verb == "list") {
                return Err(format!(
                    "Metrics API does not allow listing {}.",
                    definition.resource
                )
                .into());
            }
            let namespace = if resource == "pods" && !all_namespaces {
                Some(match namespace {
                    Some(namespace) => namespace,
                    None => client
                        .default_namespace(&cluster)
                        .await?
                        .ok_or("Cluster has no configured default namespace; pass --namespace or --all-namespaces.")?,
                })
            } else {
                None
            };
            let items = client
                .list_resources(&cluster, definition, namespace.as_deref(), None, None)
                .await?;
            print_top_metrics(&resource, &items, containers)?;
            Ok(())
        }
        Command::Events {
            cluster,
            namespace,
            all_namespaces,
            field_selector,
        } => {
            let client = api_client().await?;
            let resource = find_resource(&client.api_resources(&cluster).await?, "events")?;
            let namespace = if resource.namespaced && !all_namespaces {
                match namespace {
                    Some(namespace) => Some(namespace),
                    None => client.default_namespace(&cluster).await?,
                }
            } else {
                None
            };
            let items = client
                .list_resources(
                    &cluster,
                    &resource,
                    namespace.as_deref(),
                    None,
                    field_selector.as_deref(),
                )
                .await?;
            print_resources(&items, "table")?;
            Ok(())
        }
        Command::Describe {
            cluster,
            resource,
            name,
            namespace,
        } => {
            let client = api_client().await?;
            let resources = client.api_resources(&cluster).await?;
            let definition = find_resource(&resources, &resource)?;
            let namespace = if definition.namespaced {
                Some(match namespace {
                    Some(namespace) => namespace,
                    None => client
                        .default_namespace(&cluster)
                        .await?
                        .ok_or("Pass --namespace for this namespaced resource.")?,
                })
            } else {
                None
            };
            let object = client
                .get_resource(&cluster, &definition, namespace.as_deref(), &name)
                .await?;
            let events = if let Ok(events_resource) = find_resource(&resources, "events") {
                client
                    .list_resources(
                        &cluster,
                        &events_resource,
                        namespace.as_deref(),
                        None,
                        Some(&format!("involvedObject.name={name}")),
                    )
                    .await?
            } else {
                Vec::new()
            };
            print!("{}", describe_resource(&object, &events)?);
            Ok(())
        }
        Command::XRay {
            cluster,
            resource,
            name,
            namespace,
            depth,
        } => {
            let client = api_client().await?;
            let definition = find_resource(&client.api_resources(&cluster).await?, &resource)?;
            let namespace = if definition.namespaced {
                Some(match namespace {
                    Some(namespace) => namespace,
                    None => client
                        .default_namespace(&cluster)
                        .await?
                        .ok_or("Pass --namespace for this namespaced resource.")?,
                })
            } else {
                None
            };
            let response = client
                .xray_resource(&cluster, &definition, &name, namespace.as_deref(), depth)
                .await?;
            print_xray(&response);
            Ok(())
        }
        Command::UsedBy {
            cluster,
            resource,
            name,
            namespace,
        } => {
            let client = api_client().await?;
            let definition = find_resource(&client.api_resources(&cluster).await?, &resource)?;
            let namespace = if definition.namespaced {
                Some(match namespace {
                    Some(namespace) => namespace,
                    None => client
                        .default_namespace(&cluster)
                        .await?
                        .ok_or("Pass --namespace for this namespaced resource.")?,
                })
            } else {
                None
            };
            let response = client
                .used_by_resource(&cluster, &definition, &name, namespace.as_deref())
                .await?;
            print_xray(&response);
            Ok(())
        }
        Command::Pulses { cluster } => {
            let client = api_client().await?;
            let response = client.pulses(&cluster).await?;
            print_pulses(&response);
            Ok(())
        }
        Command::CanI {
            cluster,
            verb,
            resource,
            namespace,
            name,
        } => {
            let client = api_client().await?;
            let (resource, subresource) = resource
                .split_once('/')
                .map(|(resource, subresource)| (resource, Some(subresource)))
                .unwrap_or((&resource, None));
            let definition = find_resource(&client.api_resources(&cluster).await?, resource)?;
            let namespace = if definition.namespaced {
                Some(match namespace {
                    Some(namespace) => namespace,
                    None => client
                        .default_namespace(&cluster)
                        .await?
                        .ok_or("Cluster has no configured default namespace; pass --namespace.")?,
                })
            } else {
                if namespace.is_some() {
                    return Err("--namespace cannot be used with a cluster-scoped resource.".into());
                }
                None
            };
            let response = client
                .review_access(
                    &cluster,
                    &verb,
                    &definition,
                    subresource,
                    namespace.as_deref(),
                    name.as_deref(),
                )
                .await?;
            print_access_review(&response);
            Ok(())
        }
        Command::ListAccessRules { cluster, namespace } => {
            let client = api_client().await?;
            let namespace = match namespace {
                Some(namespace) => namespace,
                None => client
                    .default_namespace(&cluster)
                    .await?
                    .ok_or("SelfSubjectRulesReview needs a namespace; pass --namespace.")?,
            };
            let response = client.review_rules(&cluster, &namespace).await?;
            print_access_rules(&namespace, &response);
            Ok(())
        }
        Command::Logs {
            cluster,
            name,
            namespace,
            container,
            all_containers,
            previous,
            timestamps,
            tail_lines,
            follow,
        } => {
            let client = api_client().await?;
            let namespace = match namespace {
                Some(namespace) => namespace,
                None => client
                    .default_namespace(&cluster)
                    .await?
                    .ok_or("Pass --namespace for Pod logs.")?,
            };
            let mut previous_chunk = String::new();
            loop {
                let logs = client
                    .pod_logs(
                        &cluster,
                        &namespace,
                        &name,
                        if all_containers {
                            None
                        } else {
                            container.as_deref()
                        },
                        all_containers,
                        previous,
                        timestamps,
                        tail_lines.or(follow.then_some(500)),
                    )
                    .await?;
                if let Some(new_chunk) = logs.strip_prefix(&previous_chunk) {
                    print!("{new_chunk}");
                } else if !logs.is_empty() {
                    if !previous_chunk.is_empty() {
                        println!("\n--- log buffer changed ---");
                    }
                    print!("{logs}");
                }
                std::io::Write::flush(&mut std::io::stdout())?;
                previous_chunk = logs;
                if !follow {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        Command::Remote {
            mode,
            cluster,
            pod,
            namespace,
            container,
            command,
            stdin,
            tty,
        } => {
            let client = api_client().await?;
            let namespace = match namespace {
                Some(namespace) => namespace,
                None => client
                    .default_namespace(&cluster)
                    .await?
                    .ok_or("Pass --namespace for this Pod command.")?,
            };
            let mode = match mode {
                RemoteCommandMode::Exec => "exec",
                RemoteCommandMode::Attach => "attach",
            };
            let exit_code = client
                .remote_command(
                    &cluster,
                    &namespace,
                    &pod,
                    mode,
                    container.as_deref(),
                    &command,
                    stdin,
                    tty,
                )
                .await?;
            if exit_code == 0 {
                Ok(())
            } else {
                Err(Box::new(RemoteCommandExit(exit_code)))
            }
        }
        Command::PortForward {
            cluster,
            target_kind,
            target,
            namespace,
            address,
            local_port,
            remote_port,
        } => {
            let client = api_client().await?;
            let namespace = match namespace {
                Some(namespace) => namespace,
                None => client
                    .default_namespace(&cluster)
                    .await?
                    .ok_or("Pass --namespace for this port-forward target.")?,
            };
            run_port_forward(
                client,
                &cluster,
                &namespace,
                &target_kind,
                &target,
                SocketAddr::new(address, local_port),
                remote_port,
            )
            .await
        }
        Command::Scale {
            cluster,
            resource,
            name,
            namespace,
            replicas,
        } => {
            let client = api_client().await?;
            let definition = find_resource(&client.api_resources(&cluster).await?, &resource)?;
            if !matches!(
                definition.kind.as_str(),
                "Deployment" | "StatefulSet" | "ReplicaSet"
            ) {
                return Err(
                    format!("{} cannot be scaled by this command.", definition.kind).into(),
                );
            }
            if !definition.verbs.iter().any(|verb| verb == "patch") {
                return Err(format!(
                    "{} does not allow patch in this cluster.",
                    definition.resource
                )
                .into());
            }
            let namespace = if definition.namespaced {
                Some(match namespace {
                    Some(namespace) => namespace,
                    None => client
                        .default_namespace(&cluster)
                        .await?
                        .ok_or("Pass --namespace for this namespaced resource.")?,
                })
            } else {
                if namespace.is_some() {
                    return Err("--namespace cannot be used with a cluster-scoped resource.".into());
                }
                None
            };
            let existing = client
                .get_resource(&cluster, &definition, namespace.as_deref(), &name)
                .await?;
            let manifest = scale_manifest(
                &definition,
                &name,
                namespace.as_deref(),
                &existing["spec"],
                replicas,
            )?;
            let yaml = yaml_serde::to_string(&manifest)?;
            client
                .apply_resource(&cluster, &definition, namespace.as_deref(), &yaml)
                .await?;
            println!(
                "Scaled {}/{} to {replicas} replicas",
                definition.resource, name
            );
            Ok(())
        }
        Command::Restart {
            cluster,
            resource,
            name,
            namespace,
        } => {
            let client = api_client().await?;
            let definition = find_resource(&client.api_resources(&cluster).await?, &resource)?;
            if !matches!(
                definition.kind.as_str(),
                "Deployment" | "StatefulSet" | "DaemonSet"
            ) {
                return Err(
                    format!("{} cannot be restarted by this command.", definition.kind).into(),
                );
            }
            if !definition.verbs.iter().any(|verb| verb == "patch") {
                return Err(format!(
                    "{} does not allow patch in this cluster.",
                    definition.resource
                )
                .into());
            }
            let namespace = if definition.namespaced {
                Some(match namespace {
                    Some(namespace) => namespace,
                    None => client
                        .default_namespace(&cluster)
                        .await?
                        .ok_or("Pass --namespace for this namespaced resource.")?,
                })
            } else {
                if namespace.is_some() {
                    return Err("--namespace cannot be used with a cluster-scoped resource.".into());
                }
                None
            };
            let restarted_at = rfc3339_now()?;
            let existing = client
                .get_resource(&cluster, &definition, namespace.as_deref(), &name)
                .await?;
            let manifest = restart_manifest(
                &definition,
                &name,
                namespace.as_deref(),
                &existing["spec"],
                &restarted_at,
            )?;
            let yaml = yaml_serde::to_string(&manifest)?;
            client
                .apply_resource(&cluster, &definition, namespace.as_deref(), &yaml)
                .await?;
            println!(
                "Restarted {}/{} at {restarted_at}",
                definition.resource, name
            );
            Ok(())
        }
        Command::Trigger {
            cluster,
            resource,
            name,
            namespace,
        } => {
            let client = api_client().await?;
            let resources = client.api_resources(&cluster).await?;
            let cronjob_definition = find_resource(&resources, &resource)?;
            if cronjob_definition.kind != "CronJob" {
                return Err(format!("{} is not a CronJob.", cronjob_definition.kind).into());
            }
            if !cronjob_definition.verbs.iter().any(|verb| verb == "get") {
                return Err(format!(
                    "{} does not allow get in this cluster.",
                    cronjob_definition.resource
                )
                .into());
            }
            let namespace = if cronjob_definition.namespaced {
                Some(match namespace {
                    Some(namespace) => namespace,
                    None => client
                        .default_namespace(&cluster)
                        .await?
                        .ok_or("Pass --namespace for this namespaced resource.")?,
                })
            } else {
                return Err("CronJobs must be namespaced.".into());
            };
            let cronjob = client
                .get_resource(&cluster, &cronjob_definition, namespace.as_deref(), &name)
                .await?;
            let job_definition = find_resource(&resources, "jobs")?;
            if job_definition.kind != "Job"
                || !job_definition.verbs.iter().any(|verb| verb == "patch")
            {
                return Err("Jobs cannot be created with the current cluster permissions.".into());
            }
            let job_name = triggered_job_name(&name);
            let manifest = cronjob_job_manifest(&cronjob, &job_name, namespace.as_deref())?;
            let yaml = yaml_serde::to_string(&manifest)?;
            client
                .apply_resource(&cluster, &job_definition, namespace.as_deref(), &yaml)
                .await?;
            println!(
                "Created Job {}/{} from CronJob {}",
                namespace.as_deref().unwrap_or(""),
                job_name,
                name
            );
            Ok(())
        }
        Command::NodeScheduling {
            cluster,
            name,
            unschedulable,
        } => {
            let client = api_client().await?;
            let resources = client.api_resources(&cluster).await?;
            let node = find_resource(&resources, "nodes")?;
            if node.kind != "Node" || !node.verbs.iter().any(|verb| verb == "patch") {
                return Err("Nodes cannot be patched with the current cluster permissions.".into());
            }
            client
                .set_node_unschedulable(&cluster, &name, unschedulable)
                .await?;
            println!(
                "{} node {}",
                if unschedulable {
                    "Cordoned"
                } else {
                    "Uncordoned"
                },
                name
            );
            Ok(())
        }
        Command::DrainNode {
            cluster,
            name,
            force,
            delete_emptydir_data,
        } => {
            let client = api_client().await?;
            let report = client
                .drain_node(&cluster, &name, force, delete_emptydir_data)
                .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        Command::Apply {
            cluster,
            file,
            namespace,
        } => {
            let client = api_client().await?;
            let manifest = fs::read_to_string(&file)?;
            let resources = client.api_resources(&cluster).await?;
            let identity = manifest_identity(&manifest)?;
            let definition = resources
                .iter()
                .find(|resource| {
                    resource_api_version(resource) == identity.api_version
                        && resource.kind == identity.kind
                })
                .ok_or("YAML apiVersion/kind is not a resource available in this cluster.")?;
            let namespace = namespace.or(identity.namespace);
            let namespace = if definition.namespaced {
                Some(match namespace {
                    Some(namespace) => namespace,
                    None => client
                        .default_namespace(&cluster)
                        .await?
                        .ok_or("Pass --namespace for this namespaced manifest.")?,
                })
            } else {
                if namespace.is_some() {
                    return Err("--namespace cannot be used with a cluster-scoped resource.".into());
                }
                None
            };
            let applied = client
                .apply_resource(&cluster, definition, namespace.as_deref(), &manifest)
                .await?;
            print_resource(&applied, "yaml")?;
            Ok(())
        }
        Command::Edit {
            cluster,
            resource,
            name,
            namespace,
        } => {
            let client = api_client().await?;
            edit_resource(&client, &cluster, &resource, &name, namespace.as_deref()).await
        }
        Command::Copy {
            cluster,
            resource,
            source,
            target,
            namespace,
        } => {
            let client = api_client().await?;
            copy_resource(
                &client,
                &cluster,
                &resource,
                &source,
                &target,
                namespace.as_deref(),
            )
            .await
        }
        Command::RolloutHistory {
            cluster,
            resource,
            name,
            namespace,
            revision,
        } => {
            let client = api_client().await?;
            rollout_history(
                &client,
                &cluster,
                &resource,
                &name,
                namespace.as_deref(),
                revision,
            )
            .await
        }
        Command::RolloutUndo {
            cluster,
            resource,
            name,
            namespace,
            to_revision,
        } => {
            let client = api_client().await?;
            rollout_undo(
                &client,
                &cluster,
                &resource,
                &name,
                namespace.as_deref(),
                to_revision,
            )
            .await
        }
        Command::Delete {
            cluster,
            resource,
            names,
            namespace,
            yes,
        } => {
            let client = api_client().await?;
            let definition = find_resource(&client.api_resources(&cluster).await?, &resource)?;
            let namespace = if definition.namespaced {
                Some(match namespace {
                    Some(namespace) => namespace,
                    None => client
                        .default_namespace(&cluster)
                        .await?
                        .ok_or("Pass --namespace for this namespaced resource.")?,
                })
            } else {
                None
            };
            let mut unique_names = Vec::new();
            for name in names {
                if !unique_names.contains(&name) {
                    unique_names.push(name);
                }
            }
            let mut targets = Vec::with_capacity(unique_names.len());
            for name in &unique_names {
                let item = client
                    .get_resource(&cluster, &definition, namespace.as_deref(), name)
                    .await?;
                let uid = item["metadata"]["uid"]
                    .as_str()
                    .ok_or("Kubernetes object did not include metadata.uid.")?;
                targets.push((name.clone(), uid.to_owned()));
            }
            if !yes && !confirm_delete(&definition.resource, &unique_names)? {
                println!("Delete canceled.");
                return Ok(());
            }
            for (name, uid) in targets {
                client
                    .delete_resource(&cluster, &definition, namespace.as_deref(), &name, &uid)
                    .await?;
                println!("Deleted {}/{}", definition.resource, name);
            }
            Ok(())
        }
    }
}

async fn edit_resource(
    client: &ApiClient,
    cluster: &str,
    resource_name: &str,
    name: &str,
    namespace: Option<&str>,
) -> CliResult<()> {
    let resources = client.api_resources(cluster).await?;
    let definition = find_resource(&resources, resource_name)?;
    if !definition.verbs.iter().any(|verb| verb == "patch") {
        return Err(format!(
            "{} does not allow patch in this cluster.",
            definition.resource
        )
        .into());
    }
    let namespace = if definition.namespaced {
        Some(match namespace {
            Some(namespace) => namespace.to_owned(),
            None => client
                .default_namespace(cluster)
                .await?
                .ok_or("Pass --namespace for this namespaced resource.")?,
        })
    } else {
        if namespace.is_some() {
            return Err("--namespace cannot be used with a cluster-scoped resource.".into());
        }
        None
    };
    let object = client
        .get_resource(cluster, &definition, namespace.as_deref(), name)
        .await?;
    let original = editable_manifest_yaml(&object)?;
    let mut file = tempfile::Builder::new()
        .prefix("mini-ai-edit-")
        .suffix(".yaml")
        .tempfile()?;
    std::io::Write::write_all(&mut file, original.as_bytes())?;
    std::io::Write::flush(&mut file)?;
    let argv = configured_editor_argv()?;
    let status = ProcessCommand::new(&argv[0])
        .args(&argv[1..])
        .arg(file.path())
        .status()?;
    if !status.success() {
        return Err(format!("editor exited with status {status}").into());
    }
    let edited = fs::read_to_string(file.path())?;
    if edited.trim().is_empty() {
        return Err("Edited YAML is empty; Kubernetes object was not changed.".into());
    }
    if edited == original {
        println!("No changes made.");
        return Ok(());
    }
    let updated = client
        .apply_resource(cluster, &definition, namespace.as_deref(), &edited)
        .await?;
    print_resource(&updated, "yaml")
}

async fn copy_resource(
    client: &ApiClient,
    cluster: &str,
    resource_name: &str,
    source: &str,
    target: &str,
    namespace: Option<&str>,
) -> CliResult<()> {
    let resources = client.api_resources(cluster).await?;
    let definition = find_resource(&resources, resource_name)?;
    if !definition.verbs.iter().any(|verb| verb == "patch") {
        return Err(format!(
            "{} does not allow patch in this cluster.",
            definition.resource
        )
        .into());
    }
    let namespace = if definition.namespaced {
        Some(match namespace {
            Some(namespace) => namespace.to_owned(),
            None => client
                .default_namespace(cluster)
                .await?
                .ok_or("Pass --namespace for this namespaced resource.")?,
        })
    } else {
        if namespace.is_some() {
            return Err("--namespace cannot be used with a cluster-scoped resource.".into());
        }
        None
    };
    let object = client
        .get_resource(cluster, &definition, namespace.as_deref(), source)
        .await?;
    let manifest = copy_manifest_yaml(&object, target)?;
    let copied = client
        .apply_resource(cluster, &definition, namespace.as_deref(), &manifest)
        .await?;
    print_resource(&copied, "yaml")
}

async fn rollout_resources(
    client: &ApiClient,
    cluster: &str,
    resource_name: &str,
    name: &str,
    namespace: Option<&str>,
    require_patch: bool,
) -> CliResult<(
    ApiResourceView,
    String,
    serde_json::Value,
    Vec<RolloutRevision>,
)> {
    let resources = client.api_resources(cluster).await?;
    let deployment = find_resource(&resources, resource_name)?;
    if deployment.kind != "Deployment" {
        return Err(format!(
            "rollout history/undo supports Deployment, not {}.",
            deployment.kind
        )
        .into());
    }
    if !deployment.namespaced {
        return Err(
            "Deployment discovery unexpectedly marked this resource cluster-scoped.".into(),
        );
    }
    if !deployment.verbs.iter().any(|verb| verb == "get") {
        return Err("Deployments do not allow get in this cluster.".into());
    }
    if require_patch && !deployment.verbs.iter().any(|verb| verb == "patch") {
        return Err("Deployments do not allow patch in this cluster.".into());
    }
    let namespace = match namespace {
        Some(namespace) => namespace.to_owned(),
        None => client
            .default_namespace(cluster)
            .await?
            .ok_or("Pass --namespace for this namespaced resource.")?,
    };
    let object = client
        .get_resource(cluster, &deployment, Some(&namespace), name)
        .await?;
    let uid = object["metadata"]["uid"]
        .as_str()
        .ok_or("Deployment did not include metadata.uid.")?
        .to_owned();
    let replica_sets = find_resource(&resources, "replicasets")?;
    if replica_sets.kind != "ReplicaSet" {
        return Err("Kubernetes discovery returned a non-ReplicaSet for replicasets.".into());
    }
    if !replica_sets.verbs.iter().any(|verb| verb == "list") {
        return Err("ReplicaSets do not allow list in this cluster.".into());
    }
    let selector = label_selector_from_match_labels(&object["spec"]["selector"]["matchLabels"]);
    let items = client
        .list_resources(
            cluster,
            &replica_sets,
            Some(&namespace),
            selector.as_deref(),
            None,
        )
        .await?;
    Ok((
        deployment,
        namespace,
        object,
        rollout_revisions(&items, &uid),
    ))
}

async fn rollout_history(
    client: &ApiClient,
    cluster: &str,
    resource_name: &str,
    name: &str,
    namespace: Option<&str>,
    requested_revision: Option<u64>,
) -> CliResult<()> {
    let (_, namespace, _, revisions) =
        rollout_resources(client, cluster, resource_name, name, namespace, false).await?;
    if let Some(revision) = requested_revision {
        let saved = revisions
            .iter()
            .find(|entry| entry.revision == revision)
            .ok_or_else(|| format!("Deployment {name} has no saved revision {revision}."))?;
        println!(
            "deployment: {namespace}/{name}\nrevision: {}\nreplicaset: {}",
            saved.revision, saved.name
        );
        println!("{}", yaml_serde::to_string(&saved.pod_template)?);
        return Ok(());
    }
    println!("REVISION\tREPLICASET\tCHANGE-CAUSE");
    for revision in revisions {
        println!(
            "{}\t{}\t{}",
            revision.revision,
            revision.name,
            revision.change_cause.as_deref().unwrap_or("<none>")
        );
    }
    Ok(())
}

async fn rollout_undo(
    client: &ApiClient,
    cluster: &str,
    resource_name: &str,
    name: &str,
    namespace: Option<&str>,
    requested_revision: Option<u64>,
) -> CliResult<()> {
    let (deployment_definition, namespace, deployment, revisions) =
        rollout_resources(client, cluster, resource_name, name, namespace, true).await?;
    let current_revision =
        deployment["metadata"]["annotations"]["deployment.kubernetes.io/revision"]
            .as_str()
            .and_then(|value| value.parse::<u64>().ok())
            .or_else(|| revisions.last().map(|revision| revision.revision))
            .ok_or_else(|| format!("Deployment {name} has no rollout history."))?;
    let target = select_rollout_undo_revision(&revisions, current_revision, requested_revision)
        .ok_or_else(
            || match requested_revision.filter(|revision| *revision > 0) {
                Some(revision) => format!("Deployment {name} has no saved revision {revision}."),
                None => format!("Deployment {name} has no previous rollout revision to restore."),
            },
        )?;
    let manifest = rollout_undo_manifest(&deployment, Some(&namespace), target)?;
    let yaml = yaml_serde::to_string(&manifest)?;
    client
        .apply_resource(cluster, &deployment_definition, Some(&namespace), &yaml)
        .await?;
    println!(
        "Rolled back deployment/{name} to revision {}",
        target.revision
    );
    Ok(())
}

fn label_selector_from_match_labels(labels: &serde_json::Value) -> Option<String> {
    let labels = labels.as_object()?;
    if labels.is_empty() {
        return None;
    }
    let mut pairs = labels
        .iter()
        .filter_map(|(key, value)| value.as_str().map(|value| (key, value)))
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>();
    pairs.sort();
    (!pairs.is_empty()).then(|| pairs.join(","))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RolloutRevision {
    revision: u64,
    name: String,
    change_cause: Option<String>,
    pod_template: serde_json::Value,
}

fn rollout_revisions(
    replica_sets: &[serde_json::Value],
    deployment_uid: &str,
) -> Vec<RolloutRevision> {
    let mut revisions = replica_sets
        .iter()
        .filter_map(|replica_set| {
            let owners = replica_set["metadata"]["ownerReferences"].as_array()?;
            let owns_deployment = owners.iter().any(|owner| {
                owner["kind"] == "Deployment"
                    && owner["uid"] == deployment_uid
                    && owner["controller"] == true
            });
            if !owns_deployment {
                return None;
            }
            let metadata = &replica_set["metadata"];
            let name = metadata["name"].as_str()?.to_owned();
            let revision = metadata["annotations"]["deployment.kubernetes.io/revision"]
                .as_str()?
                .parse::<u64>()
                .ok()?;
            let pod_template = replica_set["spec"]["template"].clone();
            if !pod_template.is_object() {
                return None;
            }
            Some(RolloutRevision {
                revision,
                name,
                change_cause: metadata["annotations"]["kubernetes.io/change-cause"]
                    .as_str()
                    .map(str::to_owned),
                pod_template,
            })
        })
        .collect::<Vec<_>>();
    revisions.sort_by_key(|revision| revision.revision);
    revisions
}

fn rollout_undo_manifest(
    deployment: &serde_json::Value,
    namespace: Option<&str>,
    revision: &RolloutRevision,
) -> CliResult<serde_json::Value> {
    if deployment["kind"] != "Deployment" || !revision.pod_template.is_object() {
        return Err("Rollout undo needs a Deployment and a saved pod template.".into());
    }
    let name = deployment["metadata"]["name"]
        .as_str()
        .ok_or("Deployment did not include metadata.name.")?;
    let mut spec = deployment["spec"].clone();
    if !spec.is_object() {
        return Err("Deployment did not include a spec mapping.".into());
    }
    spec["template"] = revision.pod_template.clone();
    let mut metadata = serde_json::json!({"name": name});
    if let Some(namespace) = namespace {
        metadata["namespace"] = serde_json::Value::String(namespace.into());
    }
    Ok(serde_json::json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": metadata,
        "spec": spec,
    }))
}

fn select_rollout_undo_revision(
    revisions: &[RolloutRevision],
    current_revision: u64,
    requested_revision: Option<u64>,
) -> Option<&RolloutRevision> {
    match requested_revision.filter(|revision| *revision > 0) {
        Some(revision) => revisions.iter().find(|entry| entry.revision == revision),
        None => revisions
            .iter()
            .rev()
            .find(|entry| entry.revision < current_revision),
    }
}

fn configured_editor_argv() -> CliResult<Vec<String>> {
    let configured = env::var("VISUAL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            env::var("EDITOR")
                .ok()
                .filter(|value| !value.trim().is_empty())
        });
    editor_argv(configured.as_deref(), cfg!(windows))
}

fn editor_argv(configured: Option<&str>, windows: bool) -> CliResult<Vec<String>> {
    let Some(configured) = configured else {
        return Ok(vec![if windows { "notepad.exe" } else { "vi" }.into()]);
    };
    let argv = shlex::split(configured).ok_or("VISUAL/EDITOR contains unmatched quotes.")?;
    if argv.is_empty() || argv[0].is_empty() {
        return Err("VISUAL/EDITOR must name an editor command.".into());
    }
    Ok(argv)
}

fn editable_manifest_yaml(object: &serde_json::Value) -> CliResult<String> {
    Ok(yaml_serde::to_string(&editable_manifest_value(object)?)?)
}

fn copy_manifest_yaml(object: &serde_json::Value, name: &str) -> CliResult<String> {
    let mut manifest = editable_manifest_value(object)?;
    let metadata = manifest["metadata"]
        .as_object_mut()
        .ok_or("Kubernetes object did not include metadata.")?;
    metadata.insert("name".into(), serde_json::Value::String(name.into()));
    metadata.remove("finalizers");
    metadata.remove("ownerReferences");
    Ok(yaml_serde::to_string(&manifest)?)
}

fn editable_manifest_value(object: &serde_json::Value) -> CliResult<serde_json::Value> {
    let mut manifest = object.clone();
    let object = manifest
        .as_object_mut()
        .ok_or("Kubernetes returned an object that is not a JSON mapping.")?;
    object.remove("status");
    let metadata = object
        .get_mut("metadata")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("Kubernetes object did not include metadata.")?;
    for field in [
        "creationTimestamp",
        "deletionTimestamp",
        "deletionGracePeriodSeconds",
        "generation",
        "managedFields",
        "resourceVersion",
        "selfLink",
        "uid",
    ] {
        metadata.remove(field);
    }
    Ok(manifest)
}

fn print_help() {
    println!(
        "mini-ai commands:\n  mini-ai login\n  mini-ai logout\n  mini-ai api-resources --cluster ID\n  mini-ai get RESOURCE [NAME] --cluster ID [-n NAMESPACE | -A] [-l SELECTOR] [--field-selector SELECTOR] [--sort-by .FIELD.PATH] [-o table|wide|json|yaml] [-w]\n  mini-ai describe RESOURCE NAME --cluster ID [-n NAMESPACE]\n  mini-ai events --cluster ID [-n NAMESPACE | -A] [--field-selector SELECTOR]\nmini-ai top nodes|pods --cluster ID [-n NAMESPACE | -A] [--containers]\n  mini-ai logs POD_NAME --cluster ID [-n NAMESPACE] [--container NAME | --all-containers] [--previous] [--timestamps] [--tail LINES] [-f]\n  mini-ai exec POD_NAME --cluster ID [-n NAMESPACE] [-c CONTAINER] [--stdin] [--tty] -- COMMAND [ARG...]\n  mini-ai attach POD_NAME --cluster ID [-n NAMESPACE] [-c CONTAINER] [--stdin] [--tty]\n  mini-ai port-forward TARGET LOCAL_PORT:REMOTE_PORT --cluster ID [-n NAMESPACE] [--address 127.0.0.1]\n  TARGET: pod/NAME, service/NAME, deployment/NAME, statefulset/NAME, daemonset/NAME, replicaset/NAME\n  mini-ai scale RESOURCE NAME --cluster ID --replicas COUNT [-n NAMESPACE]\n  mini-ai restart RESOURCE NAME --cluster ID [-n NAMESPACE]\n  mini-ai trigger cronjobs NAME --cluster ID [-n NAMESPACE]\n  mini-ai cordon NODE --cluster ID\n  mini-ai uncordon NODE --cluster ID\n  mini-ai drain NODE --cluster ID [--force] [--delete-emptydir-data]\n  mini-ai apply --cluster ID --file manifest.yaml [-n NAMESPACE]\n  mini-ai edit RESOURCE NAME --cluster ID [-n NAMESPACE]\n  mini-ai copy RESOURCE SOURCE_NAME NEW_NAME --cluster ID [-n NAMESPACE]\n  mini-ai delete RESOURCE NAME [NAME...] --cluster ID [-n NAMESPACE] [-y]\n  mini-ai submit --cluster ID (--file workload.yaml [--priority-class CLASS] | --name NAME --gpu-count COUNT [--priority -100..100] [--resource-name RESOURCE] [--model MODEL] [--min-memory-mib MIB] [--node-selector key=value[,key=value...]]) [--request-id UUID]\n  mini-ai status --cluster ID --task UUID\n  mini-ai tasks list --cluster ID [--status STATUS] [--name TEXT] [--node-id NODE] [--resource-name RESOURCE] [--model MODEL] [--created-after RFC3339] [--created-before RFC3339] [--sort created_at|priority|gpu_count|status|name] [--order asc|desc] [--limit 1..100] [--cursor TOKEN] [--json]\n  mini-ai tasks describe TASK_ID --cluster ID [--json]\n\nEnvironment: MINI_AI_API_URL, OIDC_ISSUER_URL, OIDC_CLI_CLIENT_ID, MINI_AI_ACCESS_TOKEN (optional)"
    );
    println!("  mini-ai xray RESOURCE NAME --cluster ID [-n NAMESPACE] [--depth 1..4]");
    println!("  mini-ai used-by RESOURCE NAME --cluster ID [-n NAMESPACE]");
    println!("  mini-ai pulses --cluster ID");
    println!(
        "  simulated submit accepts --retry-on-node-failure; task status reports attempts and node failure reason"
    );
    println!("  simulated submit accepts --runtime-estimate-ms to provide a queue forecast hint");
    println!(
        "  mini-ai auth can-i VERB RESOURCE[/SUBRESOURCE] --cluster ID [-n NAMESPACE] [--name NAME]"
    );
    println!("  mini-ai auth can-i --list --cluster ID [-n NAMESPACE]");
    println!(
        "  mini-ai rollout history deployments NAME --cluster ID [-n NAMESPACE] [--revision N]\n  mini-ai rollout undo deployments NAME --cluster ID [-n NAMESPACE] [--to-revision N]"
    );
    println!("  mini-ai version | --version\n  mini-ai info");
}

fn print_cli_info() {
    println!(
        "API endpoint: {}",
        env::var("MINI_AI_API_URL").unwrap_or_else(|_| "<not configured>".into())
    );
    println!(
        "OIDC issuer: {}",
        env::var("OIDC_ISSUER_URL").unwrap_or_else(|_| "<not configured>".into())
    );
    println!(
        "OIDC CLI client: {}",
        env::var("OIDC_CLI_CLIENT_ID").unwrap_or_else(|_| "<not configured>".into())
    );
    println!("Authentication: set MINI_AI_ACCESS_TOKEN or run `mini-ai login`.");
}

fn cli_error(message: String) -> Box<dyn Error> {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message).into()
}

fn restart_manifest(
    definition: &ApiResourceView,
    name: &str,
    namespace: Option<&str>,
    existing_spec: &serde_json::Value,
    restarted_at: &str,
) -> CliResult<serde_json::Value> {
    if !existing_spec.is_object() || !existing_spec["template"].is_object() {
        return Err("Workload has no pod template to restart.".into());
    }
    let mut spec = existing_spec.clone();
    spec["template"]["metadata"]["annotations"]["kubectl.kubernetes.io/restartedAt"] =
        serde_json::json!(restarted_at);
    Ok(serde_json::json!({
        "apiVersion": resource_api_version(definition),
        "kind": definition.kind.clone(),
        "metadata": {"name": name, "namespace": namespace},
        "spec": spec
    }))
}

fn scale_manifest(
    definition: &ApiResourceView,
    name: &str,
    namespace: Option<&str>,
    existing_spec: &serde_json::Value,
    replicas: u32,
) -> CliResult<serde_json::Value> {
    if !existing_spec.is_object() {
        return Err("Workload has no spec to scale.".into());
    }
    let mut spec = existing_spec.clone();
    spec["replicas"] = serde_json::json!(replicas);
    Ok(serde_json::json!({
        "apiVersion": resource_api_version(definition),
        "kind": definition.kind.clone(),
        "metadata": {"name": name, "namespace": namespace},
        "spec": spec
    }))
}

fn triggered_job_name(cronjob_name: &str) -> String {
    let identifier = Uuid::new_v4().simple().to_string();
    let suffix = &identifier[..10];
    let prefix = cronjob_name.chars().take(52).collect::<String>();
    format!("{prefix}-{suffix}")
}

fn cronjob_job_manifest(
    cronjob: &serde_json::Value,
    job_name: &str,
    namespace: Option<&str>,
) -> CliResult<serde_json::Value> {
    let template = &cronjob["spec"]["jobTemplate"];
    if !template["spec"].is_object() {
        return Err("CronJob has no jobTemplate.spec.".into());
    }
    let mut metadata = template["metadata"].clone();
    if !metadata.is_object() {
        metadata = serde_json::json!({});
    }
    metadata["name"] = serde_json::json!(job_name);
    if let Some(namespace) = namespace {
        metadata["namespace"] = serde_json::json!(namespace);
    }
    let mut owner_references = metadata["ownerReferences"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let (Some(owner_name), Some(uid)) = (
        cronjob["metadata"]["name"].as_str(),
        cronjob["metadata"]["uid"].as_str(),
    ) {
        owner_references.push(serde_json::json!({
            "apiVersion": cronjob["apiVersion"].as_str().unwrap_or("batch/v1"),
            "kind": "CronJob",
            "name": owner_name,
            "uid": uid,
            "controller": true,
            "blockOwnerDeletion": true
        }));
    }
    if !owner_references.is_empty() {
        metadata["ownerReferences"] = serde_json::json!(owner_references);
    }
    Ok(serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": metadata,
        "spec": template["spec"].clone()
    }))
}

fn rfc3339_now() -> Result<String, std::time::SystemTimeError> {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let days = (elapsed.as_secs() / 86_400) as i64;
    let seconds = elapsed.as_secs() % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    let hour = seconds / 3_600;
    let minute = seconds % 3_600 / 60;
    let second = seconds % 60;
    Ok(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:09}Z",
        elapsed.subsec_nanos()
    ))
}

fn confirm_delete(resource: &str, names: &[String]) -> CliResult<bool> {
    print!(
        "Delete {resource} for {} object(s) ({})? This cannot be undone. [y/N] ",
        names.len(),
        names.join(",")
    );
    std::io::Write::flush(&mut std::io::stdout())?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

async fn api_client() -> CliResult<ApiClient> {
    let base = env::var("MINI_AI_API_URL")
        .map_err(|_| "MINI_AI_API_URL must point to the console API origin")?;
    let token = auth::access_token().await?;
    Ok(ApiClient {
        base: base.trim_end_matches('/').to_owned(),
        token,
        http: Client::new(),
    })
}

async fn run_port_forward(
    client: ApiClient,
    cluster: &str,
    namespace: &str,
    target_kind: &str,
    target: &str,
    bind: SocketAddr,
    remote_port: u16,
) -> CliResult<()> {
    let listener = TcpListener::bind(bind).await?;
    println!(
        "Forwarding from {} -> {} (press Ctrl-C to stop)",
        listener.local_addr()?,
        remote_port
    );
    std::io::Write::flush(&mut std::io::stdout())?;
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            signal = &mut shutdown => {
                signal?;
                break;
            }
            accepted = listener.accept() => {
                let (local, _) = accepted?;
                let client = client.clone();
                let cluster = cluster.to_owned();
                let namespace = namespace.to_owned();
                let target_kind = target_kind.to_owned();
                let target = target.to_owned();
                tokio::spawn(async move {
                    if let Err(error) = client
                        .port_forward_connection(
                            &cluster,
                            &target_kind,
                            &namespace,
                            &target,
                            remote_port,
                            local,
                        )
                        .await
                    {
                        eprintln!("port-forward connection closed: {error}");
                    }
                });
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
pub struct Task {
    pub id: String,
    pub name: String,
    pub gpu_count: u32,
    #[serde(default)]
    pub priority: i16,
    #[serde(default)]
    pub priority_class_name: Option<String>,
    pub status: String,
    pub current_node: Option<String>,
    pub kind: Option<String>,
    #[serde(default)]
    pub resource_name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub min_memory_mib: Option<u32>,
    #[serde(default)]
    pub retry_on_node_failure: bool,
    #[serde(default)]
    pub attempt_count: u16,
    #[serde(default)]
    pub failure_reason: Option<String>,
    #[serde(default)]
    pub runtime_estimate_ms: Option<u64>,
    #[serde(default)]
    pub queue_estimate: Option<QueueEstimateView>,
    #[serde(default)]
    pub created_at_ms: Option<i64>,
    #[serde(default)]
    pub job_uid: Option<String>,
    #[serde(default)]
    pub job_generation: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QueueEstimateView {
    pub reason: String,
    pub estimated_start_in_ms: Option<u64>,
    pub confidence: String,
    pub fallback_runtime_used: bool,
}

fn print_task(task: &Task) {
    println!("id: {}", task.id);
    println!("name: {}", task.name);
    if let Some(kind) = &task.kind {
        println!("kind: {kind}");
    }
    println!("status: {}", task.status);
    println!("gpu_count: {}", task.gpu_count);
    if task.kind.is_none() {
        println!("priority: {}", task.priority);
    }
    if let Some(priority_class_name) = &task.priority_class_name {
        println!("priority_class_name: {priority_class_name}");
    }
    if task.kind.is_none() {
        println!("attempt_count: {}", task.attempt_count);
        println!("retry_on_node_failure: {}", task.retry_on_node_failure);
        if let Some(reason) = &task.failure_reason {
            println!("failure_reason: {reason}");
        }
    }
    println!(
        "node: {}",
        task.current_node
            .as_deref()
            .unwrap_or("(queued / unassigned)")
    );
    if let Some(resource) = &task.resource_name {
        println!("resource: {resource}");
    }
    if let Some(model) = &task.model {
        println!("model: {model}");
    }
    if let Some(uid) = &task.job_uid {
        println!("kubernetes_uid: {uid}");
    }
    if let Some(generation) = task.job_generation {
        println!("kubernetes_generation: {generation}");
    }
    if let Some(runtime_estimate_ms) = task.runtime_estimate_ms {
        println!("runtime_estimate_ms: {runtime_estimate_ms}");
    }
    if let Some(estimate) = &task.queue_estimate {
        println!("queue_reason: {}", estimate.reason);
        match estimate.estimated_start_in_ms {
            Some(ms) => println!("estimated_start_in_ms: {ms}"),
            None => println!("estimated_start_in_ms: unavailable"),
        }
        println!("estimate_confidence: {}", estimate.confidence);
        if estimate.fallback_runtime_used {
            println!("estimate_note: used QUEUE_ETA_FALLBACK_RUNTIME_MS");
        }
    }
}

#[derive(Deserialize)]
struct TaskResponse {
    task: Task,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiResourceView {
    group: String,
    version: String,
    resource: String,
    kind: String,
    namespaced: bool,
    short_names: Vec<String>,
    verbs: Vec<String>,
    #[serde(default)]
    columns: Vec<ResourceColumnView>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
struct ResourceColumnView {
    name: String,
    path: String,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    width: Option<u16>,
    #[serde(default)]
    align: Option<String>,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    wide: bool,
    #[serde(default)]
    always_visible: bool,
}

#[derive(Deserialize)]
struct ResourceListResponse {
    items: Vec<serde_json::Value>,
    continue_token: Option<String>,
    resource_version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct XRayObjectView {
    relation: String,
    kind: String,
    namespace: Option<String>,
    name: String,
    #[serde(default)]
    depth: u8,
}

#[derive(Debug, Deserialize)]
struct XRayResponseView {
    root: XRayObjectView,
    related: Vec<XRayObjectView>,
    warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct NodePulseView {
    total: u32,
    ready: u32,
    unschedulable: u32,
}

#[derive(Debug, Deserialize)]
struct PodPulseView {
    total: u32,
    running: u32,
    pending: u32,
    failed: u32,
    succeeded: u32,
    unknown: u32,
}

#[derive(Debug, Deserialize)]
struct WorkloadPulseView {
    kind: String,
    total: u32,
    desired: u32,
    ready: u32,
    unavailable: u32,
}

#[derive(Debug, Deserialize)]
struct PulseResponseView {
    nodes: Option<NodePulseView>,
    pods: Option<PodPulseView>,
    workloads: Vec<WorkloadPulseView>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct AccessReviewRequestView<'a> {
    verb: &'a str,
    api_group: &'a str,
    resource: &'a str,
    subresource: Option<&'a str>,
    namespace: Option<&'a str>,
    name: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
struct AccessReviewResponseView {
    allowed: bool,
    denied: bool,
    reason: Option<String>,
    evaluation_error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResourceAccessRuleView {
    verbs: Vec<String>,
    api_groups: Vec<String>,
    resources: Vec<String>,
    resource_names: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct NonResourceAccessRuleView {
    verbs: Vec<String>,
    non_resource_urls: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct AccessRulesResponseView {
    resource_rules: Vec<ResourceAccessRuleView>,
    non_resource_rules: Vec<NonResourceAccessRuleView>,
    incomplete: bool,
    evaluation_error: Option<String>,
}

struct ResourceSnapshot {
    items: Vec<serde_json::Value>,
    resource_version: Option<String>,
}

#[derive(Deserialize)]
struct PodLogsResponse {
    logs: String,
}

#[derive(Deserialize)]
struct ClusterInfo {
    id: String,
    default_namespace: Option<String>,
}

#[derive(Serialize)]
struct Submission<'a> {
    manifest_yaml: &'a str,
    request_id: String,
}

#[derive(Serialize)]
struct SimulationSubmission<'a> {
    name: &'a str,
    gpu_count: u32,
    priority: i16,
    runtime_estimate_ms: Option<u64>,
    resource_name: Option<String>,
    model: Option<String>,
    min_memory_mib: Option<u32>,
    required_labels: BTreeMap<String, String>,
    retry_on_node_failure: bool,
}

#[derive(Clone)]
struct ApiClient {
    base: String,
    token: String,
    http: Client,
}

impl ApiClient {
    async fn api_resources(&self, cluster: &str) -> CliResult<Vec<ApiResourceView>> {
        let url = format!(
            "{}/api/v1/clusters/{}/resources",
            self.base,
            encode_path(cluster)
        );
        let response = self.http.get(url).bearer_auth(&self.token).send().await?;
        checked_json(response).await
    }

    async fn set_node_unschedulable(
        &self,
        cluster: &str,
        name: &str,
        unschedulable: bool,
    ) -> CliResult<serde_json::Value> {
        let response = self
            .http
            .put(format!(
                "{}/api/v1/clusters/{}/resources/core/v1/nodes/{}/scheduling",
                self.base,
                encode_path(cluster),
                encode_path(name),
            ))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({"unschedulable": unschedulable}))
            .send()
            .await?;
        checked_json(response).await
    }

    async fn drain_node(
        &self,
        cluster: &str,
        name: &str,
        force: bool,
        delete_emptydir_data: bool,
    ) -> CliResult<serde_json::Value> {
        let response = self
            .http
            .post(format!(
                "{}/api/v1/clusters/{}/nodes/{}/drain",
                self.base,
                encode_path(cluster),
                encode_path(name),
            ))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({
                "force": force,
                "delete_emptydir_data": delete_emptydir_data,
            }))
            .send()
            .await?;
        checked_json(response).await
    }

    async fn default_namespace(&self, cluster: &str) -> CliResult<Option<String>> {
        let response = self
            .http
            .get(format!("{}/api/v1/clusters", self.base))
            .bearer_auth(&self.token)
            .send()
            .await?;
        let clusters: Vec<ClusterInfo> = checked_json(response).await?;
        Ok(clusters
            .into_iter()
            .find(|entry| entry.id == cluster)
            .and_then(|entry| entry.default_namespace))
    }

    async fn list_resources(
        &self,
        cluster: &str,
        resource: &ApiResourceView,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
    ) -> CliResult<Vec<serde_json::Value>> {
        Ok(self
            .list_resources_snapshot(cluster, resource, namespace, label_selector, field_selector)
            .await?
            .items)
    }

    async fn list_resources_snapshot(
        &self,
        cluster: &str,
        resource: &ApiResourceView,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
    ) -> CliResult<ResourceSnapshot> {
        let group = encode_path(&resource.group);
        let path = format!(
            "{}/api/v1/clusters/{}/resources/{}/{}/{}",
            self.base,
            encode_path(cluster),
            group,
            encode_path(&resource.version),
            encode_path(&resource.resource),
        );
        let mut continuation = None;
        let mut items = Vec::new();
        let mut resource_version = None;
        loop {
            let mut request = self
                .http
                .get(&path)
                .bearer_auth(&self.token)
                .query(&[("limit", 500)]);
            if let Some(namespace) = namespace {
                request = request.query(&[("namespace", namespace)]);
            }
            if let Some(selector) = label_selector {
                request = request.query(&[("label_selector", selector)]);
            }
            if let Some(selector) = field_selector {
                request = request.query(&[("field_selector", selector)]);
            }
            if let Some(token) = continuation.as_deref() {
                request = request.query(&[("continue_token", token)]);
            }
            let page: ResourceListResponse = checked_json(request.send().await?).await?;
            items.extend(page.items);
            if resource_version.is_none() {
                resource_version = page.resource_version;
            }
            continuation = page.continue_token;
            if continuation.is_none() {
                break;
            }
        }
        Ok(ResourceSnapshot {
            items,
            resource_version,
        })
    }

    async fn watch_resources(
        &self,
        cluster: &str,
        resource: &ApiResourceView,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
        resource_version: Option<&str>,
    ) -> CliResult<reqwest::Response> {
        let path = format!(
            "{}/api/v1/clusters/{}/watch/{}/{}/{}",
            self.base,
            encode_path(cluster),
            encode_path(&resource.group),
            encode_path(&resource.version),
            encode_path(&resource.resource),
        );
        let mut request = self.http.get(path).bearer_auth(&self.token);
        if let Some(namespace) = namespace {
            request = request.query(&[("namespace", namespace)]);
        }
        if let Some(selector) = label_selector {
            request = request.query(&[("label_selector", selector)]);
        }
        if let Some(selector) = field_selector {
            request = request.query(&[("field_selector", selector)]);
        }
        if let Some(resource_version) = resource_version {
            request = request.query(&[("resource_version", resource_version)]);
        }
        let response = request.send().await?;
        if !response.status().is_success() {
            let _: serde_json::Value = checked_json(response).await?;
            return Err("Kubernetes watch request failed.".into());
        }
        Ok(response)
    }

    async fn get_resource(
        &self,
        cluster: &str,
        resource: &ApiResourceView,
        namespace: Option<&str>,
        name: &str,
    ) -> CliResult<serde_json::Value> {
        let url = format!(
            "{}/api/v1/clusters/{}/resources/{}/{}/{}/{}",
            self.base,
            encode_path(cluster),
            encode_path(&resource.group),
            encode_path(&resource.version),
            encode_path(&resource.resource),
            encode_path(name),
        );
        let mut request = self.http.get(url).bearer_auth(&self.token);
        if let Some(namespace) = namespace {
            request = request.query(&[("namespace", namespace)]);
        }
        checked_json(request.send().await?).await
    }

    async fn xray_resource(
        &self,
        cluster: &str,
        resource: &ApiResourceView,
        name: &str,
        namespace: Option<&str>,
        depth: u8,
    ) -> CliResult<XRayResponseView> {
        let url = format!(
            "{}/api/v1/clusters/{}/resources/{}/{}/{}/{}/xray",
            self.base,
            encode_path(cluster),
            encode_path(&resource.group),
            encode_path(&resource.version),
            encode_path(&resource.resource),
            encode_path(name),
        );
        let mut request = self.http.get(url).bearer_auth(&self.token);
        if let Some(namespace) = namespace {
            request = request.query(&[("namespace", namespace)]);
        }
        request = request.query(&[("depth", depth)]);
        checked_json(request.send().await?).await
    }

    async fn used_by_resource(
        &self,
        cluster: &str,
        resource: &ApiResourceView,
        name: &str,
        namespace: Option<&str>,
    ) -> CliResult<XRayResponseView> {
        let url = format!(
            "{}/api/v1/clusters/{}/resources/{}/{}/{}/{}/used-by",
            self.base,
            encode_path(cluster),
            encode_path(&resource.group),
            encode_path(&resource.version),
            encode_path(&resource.resource),
            encode_path(name),
        );
        let mut request = self.http.get(url).bearer_auth(&self.token);
        if let Some(namespace) = namespace {
            request = request.query(&[("namespace", namespace)]);
        }
        checked_json(request.send().await?).await
    }

    async fn pulses(&self, cluster: &str) -> CliResult<PulseResponseView> {
        let url = format!(
            "{}/api/v1/clusters/{}/pulses",
            self.base,
            encode_path(cluster)
        );
        let response = self.http.get(url).bearer_auth(&self.token).send().await?;
        checked_json(response).await
    }

    async fn review_access(
        &self,
        cluster: &str,
        verb: &str,
        resource: &ApiResourceView,
        subresource: Option<&str>,
        namespace: Option<&str>,
        name: Option<&str>,
    ) -> CliResult<AccessReviewResponseView> {
        let url = format!(
            "{}/api/v1/clusters/{}/authorization",
            self.base,
            encode_path(cluster)
        );
        let response = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&AccessReviewRequestView {
                verb,
                api_group: if resource.group == "core" {
                    ""
                } else {
                    &resource.group
                },
                resource: &resource.resource,
                subresource,
                namespace,
                name,
            })
            .send()
            .await?;
        checked_json(response).await
    }

    async fn review_rules(
        &self,
        cluster: &str,
        namespace: &str,
    ) -> CliResult<AccessRulesResponseView> {
        let url = format!(
            "{}/api/v1/clusters/{}/authorization/rules",
            self.base,
            encode_path(cluster)
        );
        let response = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&serde_json::json!({"namespace": namespace}))
            .send()
            .await?;
        checked_json(response).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn pod_logs(
        &self,
        cluster: &str,
        namespace: &str,
        name: &str,
        container: Option<&str>,
        all_containers: bool,
        previous: bool,
        timestamps: bool,
        tail_lines: Option<u32>,
    ) -> CliResult<String> {
        let url = format!(
            "{}/api/v1/clusters/{}/pods/{}/{}/logs",
            self.base,
            encode_path(cluster),
            encode_path(namespace),
            encode_path(name),
        );
        let mut request = self.http.get(url).bearer_auth(&self.token).query(&[
            ("previous", previous),
            ("timestamps", timestamps),
            ("all_containers", all_containers),
        ]);
        if let Some(container) = container {
            request = request.query(&[("container", container)]);
        }
        if let Some(tail_lines) = tail_lines {
            request = request.query(&[("tail_lines", tail_lines)]);
        }
        Ok(checked_json::<PodLogsResponse>(request.send().await?)
            .await?
            .logs)
    }

    #[allow(clippy::too_many_arguments)]
    async fn remote_command(
        &self,
        cluster: &str,
        namespace: &str,
        pod: &str,
        mode: &str,
        container: Option<&str>,
        command: &[String],
        stdin: bool,
        tty: bool,
    ) -> CliResult<i32> {
        let url = remote_command_url(
            &self.base, cluster, namespace, pod, mode, container, command, stdin, tty,
        )?;
        let mut request = url.as_str().into_client_request()?;
        request.headers_mut().insert(
            tokio_tungstenite::tungstenite::http::header::AUTHORIZATION,
            format!("Bearer {}", self.token).parse()?,
        );
        let (socket, _) = connect_async(request).await.map_err(|error| match error {
            tokio_tungstenite::tungstenite::Error::Http(response) => {
                let detail = response
                    .body()
                    .as_ref()
                    .map(|body| String::from_utf8_lossy(body).into_owned())
                    .unwrap_or_default();
                std::io::Error::other(format!(
                    "remote-command WebSocket failed with HTTP {}: {}",
                    response.status(),
                    detail
                ))
            }
            other => std::io::Error::other(format!("remote-command WebSocket failed: {other}")),
        })?;
        run_remote_socket(socket, stdin, tty).await
    }

    async fn port_forward_connection(
        &self,
        cluster: &str,
        target_kind: &str,
        namespace: &str,
        target: &str,
        remote_port: u16,
        local: TcpStream,
    ) -> CliResult<()> {
        let url = port_forward_url(
            &self.base,
            cluster,
            target_kind,
            namespace,
            target,
            remote_port,
        )?;
        let mut request = url.as_str().into_client_request()?;
        request.headers_mut().insert(
            tokio_tungstenite::tungstenite::http::header::AUTHORIZATION,
            format!("Bearer {}", self.token).parse()?,
        );
        let (socket, _) = connect_async(request).await?;
        let (mut sink, mut source) = socket.split();
        let (mut local_reader, mut local_writer) = local.into_split();
        let local_to_remote = async {
            let mut buffer = vec![0; 16 * 1024];
            loop {
                let read = local_reader.read(&mut buffer).await?;
                if read == 0 {
                    let _ = sink.send(Message::Close(None)).await;
                    return Ok::<(), std::io::Error>(());
                }
                if sink
                    .send(Message::Binary(buffer[..read].to_vec().into()))
                    .await
                    .is_err()
                {
                    return Ok(());
                }
            }
        };
        let remote_to_local = async {
            while let Some(message) = source.next().await {
                match message {
                    Ok(Message::Binary(frame)) => local_writer.write_all(&frame).await?,
                    Ok(Message::Close(_)) | Err(_) => break,
                    Ok(Message::Ping(_))
                    | Ok(Message::Text(_))
                    | Ok(Message::Pong(_))
                    | Ok(Message::Frame(_)) => {}
                }
            }
            local_writer.shutdown().await?;
            Ok::<(), std::io::Error>(())
        };
        tokio::select! {
            result = local_to_remote => result?,
            result = remote_to_local => result?,
        }
        Ok(())
    }

    async fn apply_resource(
        &self,
        cluster: &str,
        resource: &ApiResourceView,
        namespace: Option<&str>,
        manifest_yaml: &str,
    ) -> CliResult<serde_json::Value> {
        let url = format!(
            "{}/api/v1/clusters/{}/resources/{}/{}/{}",
            self.base,
            encode_path(cluster),
            encode_path(&resource.group),
            encode_path(&resource.version),
            encode_path(&resource.resource),
        );
        let response = self
            .http
            .put(url)
            .bearer_auth(&self.token)
            .json(&serde_json::json!({
                "namespace": namespace,
                "manifest_yaml": manifest_yaml,
            }))
            .send()
            .await?;
        checked_json(response).await
    }

    async fn delete_resource(
        &self,
        cluster: &str,
        resource: &ApiResourceView,
        namespace: Option<&str>,
        name: &str,
        uid: &str,
    ) -> CliResult<()> {
        let url = format!(
            "{}/api/v1/clusters/{}/resources/{}/{}/{}/{}",
            self.base,
            encode_path(cluster),
            encode_path(&resource.group),
            encode_path(&resource.version),
            encode_path(&resource.resource),
            encode_path(name),
        );
        let mut request = self
            .http
            .delete(url)
            .bearer_auth(&self.token)
            .query(&[("uid", uid)]);
        if let Some(namespace) = namespace {
            request = request.query(&[("namespace", namespace)]);
        }
        let response = request.send().await?;
        if !response.status().is_success() {
            return checked_json::<serde_json::Value>(response)
                .await
                .map(|_| ());
        }
        Ok(())
    }

    async fn submit_yaml(
        &self,
        cluster: &str,
        yaml: &str,
        request_id: Uuid,
        priority_class_name: Option<&str>,
    ) -> CliResult<Task> {
        let yaml = if let Some(priority_class_name) = priority_class_name {
            let resources = self.api_resources(cluster).await?;
            let resource = resources
                .iter()
                .find(|resource| {
                    resource.kind == "PriorityClass"
                        && resource.group == "scheduling.k8s.io"
                        && resource.version == "v1"
                        && resource.resource == "priorityclasses"
                        && resource.verbs.iter().any(|verb| verb == "list")
                })
                .ok_or("当前集群未发现可列出的 scheduling.k8s.io/v1 PriorityClass 资源。")?;
            let classes = self
                .list_resources(cluster, resource, None, None, None)
                .await?;
            if !classes
                .iter()
                .any(|class| class["metadata"]["name"].as_str() == Some(priority_class_name))
            {
                return Err(format!(
                    "PriorityClass `{priority_class_name}` 不存在或当前凭证无法读取。 "
                )
                .into());
            }
            apply_priority_class_yaml(yaml, priority_class_name)?
        } else {
            yaml.to_owned()
        };
        let url = format!(
            "{}/api/v1/clusters/{}/tasks",
            self.base,
            encode_path(cluster)
        );
        let response = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&Submission {
                manifest_yaml: &yaml,
                request_id: request_id.to_string(),
            })
            .send()
            .await?;
        let response = checked_json::<TaskResponse>(response).await?;
        Ok(response.task)
    }

    async fn submit_simulated(
        &self,
        cluster: &str,
        submission: SimulationSubmission<'_>,
        request_id: Uuid,
    ) -> CliResult<Task> {
        let url = format!(
            "{}/api/v1/clusters/{}/tasks",
            self.base,
            encode_path(cluster)
        );
        let response = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .header("Idempotency-Key", request_id.to_string())
            .json(&submission)
            .send()
            .await?;
        let response = checked_json::<TaskResponse>(response).await?;
        Ok(response.task)
    }

    async fn task_status(&self, cluster: &str, id: Uuid) -> CliResult<Task> {
        let url = format!(
            "{}/api/v1/clusters/{}/tasks/{}",
            self.base,
            encode_path(cluster),
            id,
        );
        let response = self.http.get(url).bearer_auth(&self.token).send().await?;
        let body = checked_json::<serde_json::Value>(response).await?;
        serde_json::from_value(
            body.get("task")
                .cloned()
                .ok_or("任务详情响应缺少 task 字段。")?,
        )
        .map_err(Into::into)
    }

    async fn list_tasks(
        &self,
        cluster: &str,
        query: &TaskListQuery,
    ) -> CliResult<(serde_json::Value, Vec<Task>, Option<String>)> {
        let mut params = vec![
            ("sort", query.sort.as_str().to_owned()),
            ("order", query.order.as_str().to_owned()),
            ("limit", query.limit.to_string()),
        ];
        for (name, value) in [
            ("status", query.status.as_deref().map(str::to_owned)),
            ("name", query.name.clone()),
            ("node_id", query.node_id.clone()),
            ("resource_name", query.resource_name.clone()),
            ("model", query.model.clone()),
            (
                "created_after",
                query
                    .created_after_ms
                    .and_then(chrono::DateTime::from_timestamp_millis)
                    .map(|time| time.to_rfc3339()),
            ),
            (
                "created_before",
                query
                    .created_before_ms
                    .and_then(chrono::DateTime::from_timestamp_millis)
                    .map(|time| time.to_rfc3339()),
            ),
            ("cursor", query.cursor.clone()),
        ] {
            if let Some(value) = value {
                params.push((name, value));
            }
        }
        let url = format!(
            "{}/api/v1/clusters/{}/tasks",
            self.base,
            encode_path(cluster)
        );
        let response = self
            .http
            .get(url)
            .query(&params)
            .bearer_auth(&self.token)
            .send()
            .await?;
        let value = checked_json::<serde_json::Value>(response).await?;
        let items = serde_json::from_value(
            value
                .get("items")
                .cloned()
                .ok_or("任务列表响应缺少 items 字段。")?,
        )?;
        let cursor = value
            .get("next_cursor")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        Ok((value, items, cursor))
    }

    async fn task_detail(&self, cluster: &str, id: Uuid) -> CliResult<serde_json::Value> {
        let url = format!(
            "{}/api/v1/clusters/{}/tasks/{}",
            self.base,
            encode_path(cluster),
            id
        );
        let response = self.http.get(url).bearer_auth(&self.token).send().await?;
        checked_json(response).await
    }
}

fn apply_priority_class_yaml(yaml: &str, name: &str) -> CliResult<String> {
    let parsed: yaml_serde::Value = yaml_serde::from_str(yaml)?;
    let mut manifest = serde_json::to_value(parsed)?;
    let pod_spec = manifest
        .get_mut("spec")
        .and_then(|spec| spec.get_mut("template"))
        .and_then(|template| template.get_mut("spec"))
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("YAML 必须是 Job 或 Deployment，并包含 spec.template.spec。")?;
    pod_spec.insert(
        "priorityClassName".into(),
        serde_json::Value::String(name.to_owned()),
    );
    Ok(yaml_serde::to_string(&manifest)?)
}

#[allow(clippy::too_many_arguments)]
fn remote_command_url(
    base: &str,
    cluster: &str,
    namespace: &str,
    pod: &str,
    mode: &str,
    container: Option<&str>,
    command: &[String],
    stdin: bool,
    tty: bool,
) -> CliResult<Url> {
    let mut url = Url::parse(&format!(
        "{}/api/v1/clusters/{}/pods/{}/{}/remote/{mode}",
        base.trim_end_matches('/'),
        encode_path(cluster),
        encode_path(namespace),
        encode_path(pod),
    ))?;
    url.set_scheme(match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return Err("MINI_AI_API_URL must use http or https.".into()),
    })
    .map_err(|_| "Cannot construct a WebSocket API URL.")?;
    let mut query = url.query_pairs_mut();
    if let Some(container) = container {
        query.append_pair("container", container);
    }
    if !command.is_empty() {
        query.append_pair("command", &serde_json::to_string(command)?);
    }
    query
        .append_pair("stdin", if stdin { "true" } else { "false" })
        .append_pair("tty", if tty { "true" } else { "false" });
    drop(query);
    Ok(url)
}

fn port_forward_url(
    base: &str,
    cluster: &str,
    target_kind: &str,
    namespace: &str,
    target: &str,
    port: u16,
) -> CliResult<Url> {
    if port == 0 {
        return Err("Remote port must be between 1 and 65535.".into());
    }
    let mut url = Url::parse(&format!(
        "{}/api/v1/clusters/{}/{}/{}/{}/port-forward/{port}",
        base.trim_end_matches('/'),
        encode_path(cluster),
        encode_path(target_kind),
        encode_path(namespace),
        encode_path(target),
    ))?;
    url.set_scheme(match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return Err("MINI_AI_API_URL must use http or https.".into()),
    })
    .map_err(|_| "Cannot construct a WebSocket API URL.")?;
    Ok(url)
}

fn remote_channel_frame(channel: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 1);
    frame.push(channel);
    frame.extend_from_slice(payload);
    frame
}

fn remote_command_exit_code(payload: &[u8]) -> Option<i32> {
    let status: serde_json::Value = serde_json::from_slice(payload).ok()?;
    if status["status"] == "Success" {
        return Some(0);
    }
    status["details"]["causes"]
        .as_array()?
        .iter()
        .find(|cause| cause["reason"] == "ExitCode")?["message"]
        .as_str()?
        .parse()
        .ok()
}

async fn run_remote_socket<S>(
    socket: tokio_tungstenite::WebSocketStream<S>,
    stdin_enabled: bool,
    tty: bool,
) -> CliResult<i32>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let _raw_terminal = RawTerminalGuard::new(tty)?;
    let (mut socket_sink, mut socket_stream) = socket.split();
    let (outbound, mut queued_frames) = mpsc::channel::<Vec<u8>>(32);
    let writer = tokio::spawn(async move {
        while let Some(frame) = queued_frames.recv().await {
            if socket_sink
                .send(Message::Binary(frame.into()))
                .await
                .is_err()
            {
                break;
            }
        }
        let _ = socket_sink.close().await;
    });
    let (input_tx, mut input_rx) = mpsc::channel::<Option<Vec<u8>>>(32);
    if stdin_enabled {
        tokio::spawn(async move {
            let mut stdin = tokio::io::stdin();
            loop {
                let mut data = vec![0; 4096];
                match stdin.read(&mut data).await {
                    Ok(0) | Err(_) => {
                        let _ = input_tx.send(None).await;
                        break;
                    }
                    Ok(read) => {
                        data.truncate(read);
                        if input_tx.send(Some(data)).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
    } else {
        drop(input_tx);
    }
    let mut input_open = stdin_enabled;
    let mut resize = tokio::time::interval(Duration::from_millis(500));
    let mut exit_code = 0;
    loop {
        tokio::select! {
            input = input_rx.recv(), if input_open => match input {
                Some(Some(data)) => {
                    outbound.send(remote_channel_frame(0, &data)).await?;
                }
                Some(None) | None => {
                    outbound.send(vec![255, 0]).await?;
                    input_open = false;
                }
            },
            message = socket_stream.next() => match message {
                Some(Ok(Message::Binary(frame))) if !frame.is_empty() => match frame[0] {
                    1 | 2 => {
                        if frame[0] == 1 {
                            let mut output = tokio::io::stdout();
                            output.write_all(&frame[1..]).await?;
                            output.flush().await?;
                        } else {
                            let mut output = tokio::io::stderr();
                            output.write_all(&frame[1..]).await?;
                            output.flush().await?;
                        }
                    }
                    3 => {
                        exit_code = remote_command_exit_code(&frame[1..]).unwrap_or(1);
                        break;
                    }
                    _ => {}
                },
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => {},
                Some(Err(error)) => return Err(error.into()),
            },
            _ = resize.tick(), if tty => {
                if let Ok((width, height)) = size() {
                    let payload = serde_json::to_vec(&serde_json::json!({
                        "Width": width,
                        "Height": height,
                    }))?;
                    outbound.send(remote_channel_frame(4, &payload)).await?;
                }
            },
        }
    }
    drop(outbound);
    let _ = writer.await;
    Ok(exit_code)
}

struct ManifestIdentity {
    api_version: String,
    kind: String,
    namespace: Option<String>,
}

fn manifest_identity(yaml: &str) -> CliResult<ManifestIdentity> {
    let parsed: yaml_serde::Value = yaml_serde::from_str(yaml)?;
    let value = serde_json::to_value(parsed)?;
    Ok(ManifestIdentity {
        api_version: value["apiVersion"]
            .as_str()
            .ok_or("YAML needs apiVersion.")?
            .to_owned(),
        kind: value["kind"].as_str().ok_or("YAML needs kind.")?.to_owned(),
        namespace: value["metadata"]["namespace"].as_str().map(str::to_owned),
    })
}

fn resource_api_version(resource: &ApiResourceView) -> String {
    if resource.group == "core" {
        resource.version.clone()
    } else {
        format!("{}/{}", resource.group, resource.version)
    }
}

fn find_resource(resources: &[ApiResourceView], query: &str) -> CliResult<ApiResourceView> {
    let normalized = query.to_ascii_lowercase();
    let (name, group) = normalized
        .split_once('.')
        .map(|(name, group)| (name, Some(group)))
        .unwrap_or((normalized.as_str(), None));
    resources
        .iter()
        .find(|resource| {
            group.is_none_or(|group| resource.group == group)
                && (resource.resource.eq_ignore_ascii_case(name)
                    || resource.kind.eq_ignore_ascii_case(name)
                    || resource.short_names.iter().any(|alias| alias.eq_ignore_ascii_case(name)))
        })
        .cloned()
        .ok_or_else(|| format!("资源 `{query}` 不存在，或当前凭证无法发现该资源。您可以运行 `mini-ai api-resources` 查看资源名。 ").into())
}

fn print_api_resources(resources: &[ApiResourceView]) {
    println!("NAME\tSHORTNAMES\tAPIVERSION\tNAMESPACED\tKIND\tVERBS");
    for resource in resources {
        let api_version = if resource.group == "core" {
            resource.version.clone()
        } else {
            format!("{}/{}", resource.group, resource.version)
        };
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            resource.resource,
            resource.short_names.join(","),
            api_version,
            resource.namespaced,
            resource.kind,
            resource.verbs.join(","),
        );
    }
}

fn print_resources(items: &[serde_json::Value], output: &str) -> CliResult<()> {
    print_resources_with_columns(items, output, &[])
}

fn select_resource_columns(
    columns: &[ResourceColumnView],
    namespace: Option<&str>,
) -> Vec<ResourceColumnView> {
    let scoped = namespace.map(|namespace| {
        columns
            .iter()
            .filter(|column| column.namespace.as_deref() == Some(namespace))
            .collect::<Vec<_>>()
    });
    if let Some(scoped) = scoped.filter(|columns| !columns.is_empty()) {
        return scoped.into_iter().cloned().collect();
    }
    columns
        .iter()
        .filter(|column| column.namespace.is_none())
        .cloned()
        .collect()
}

fn print_resources_with_columns(
    items: &[serde_json::Value],
    output: &str,
    columns: &[ResourceColumnView],
) -> CliResult<()> {
    match output {
        "json" => println!("{}", serde_json::to_string_pretty(items)?),
        "yaml" => println!("{}", yaml_serde::to_string(items)?),
        _ => print!(
            "{}",
            render_resource_table(items, columns, output == "wide")
        ),
    }
    Ok(())
}

fn render_resource_table(
    items: &[serde_json::Value],
    columns: &[ResourceColumnView],
    wide: bool,
) -> String {
    let kind = items
        .first()
        .and_then(|item| item["kind"].as_str())
        .unwrap_or("");
    if columns.is_empty() {
        return render_default_resource_table(items, wide, kind);
    }
    let mut visible = columns
        .iter()
        .filter(|column| !column.hidden && (!column.wide || wide || column.always_visible))
        .cloned()
        .collect::<Vec<_>>();
    if wide {
        for column in default_wide_columns(kind) {
            if !visible
                .iter()
                .any(|current| current.name == column.name || current.path == column.path)
            {
                visible.push(column);
            }
        }
    }
    if visible.is_empty() {
        return render_default_resource_table(items, wide, kind);
    }
    if visible
        .iter()
        .all(|column| column.width.is_none() && column.align.is_none())
    {
        let mut output = String::new();
        output.push_str(
            &visible
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>()
                .join("\t"),
        );
        output.push('\n');
        for item in items {
            output.push_str(
                &visible
                    .iter()
                    .map(|column| json_column_value(item, &column.path))
                    .collect::<Vec<_>>()
                    .join("\t"),
            );
            output.push('\n');
        }
        return output;
    }
    let rows = items
        .iter()
        .map(|item| {
            visible
                .iter()
                .map(|column| json_column_value(item, &column.path))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let widths = visible
        .iter()
        .enumerate()
        .map(|(index, column)| {
            column.width.map_or_else(
                || {
                    rows.iter()
                        .map(|row| row[index].chars().count())
                        .chain(std::iter::once(column.name.chars().count()))
                        .max()
                        .unwrap_or(1)
                },
                usize::from,
            )
        })
        .collect::<Vec<_>>();
    let mut output = String::new();
    for (index, column) in visible.iter().enumerate() {
        if index > 0 {
            output.push_str("  ");
        }
        output.push_str(&pad_column(
            &column.name,
            widths[index],
            column.align.as_deref(),
        ));
    }
    output.push('\n');
    for row in rows {
        for (index, (column, value)) in visible.iter().zip(row).enumerate() {
            if index > 0 {
                output.push_str("  ");
            }
            output.push_str(&pad_column(&value, widths[index], column.align.as_deref()));
        }
        output.push('\n');
    }
    output
}

fn render_default_resource_table(items: &[serde_json::Value], wide: bool, kind: &str) -> String {
    let extra = if wide {
        default_wide_columns(kind)
    } else {
        Vec::new()
    };
    let mut headers = vec!["NAME", "NAMESPACE", "STATUS", "AGE"];
    headers.extend(extra.iter().map(|column| column.name.as_str()));
    let mut output = format!("{}\n", headers.join("\t"));
    for item in items {
        let metadata = &item["metadata"];
        let name = metadata["name"].as_str().unwrap_or("?");
        let namespace = metadata["namespace"].as_str().unwrap_or("-");
        let status = item["status"]["phase"]
            .as_str()
            .or_else(|| {
                item["status"]["conditions"]
                    .as_array()
                    .and_then(|conditions| {
                        conditions
                            .iter()
                            .find(|condition| condition["status"] == "True")
                            .and_then(|condition| condition["type"].as_str())
                    })
            })
            .unwrap_or("-");
        let age = metadata["creationTimestamp"].as_str().unwrap_or("-");
        let mut values = vec![
            name.to_owned(),
            namespace.to_owned(),
            status.to_owned(),
            age.to_owned(),
        ];
        values.extend(
            extra
                .iter()
                .map(|column| json_column_value(item, &column.path)),
        );
        output.push_str(&format!("{}\n", values.join("\t")));
    }
    output
}

fn default_wide_columns(kind: &str) -> Vec<ResourceColumnView> {
    let definitions = match kind {
        "Pod" => vec![
            ("NODE", ".spec.nodeName"),
            ("POD-IP", ".status.podIP"),
            ("RESTARTS", ".status.containerStatuses[0].restartCount"),
        ],
        "Service" => vec![
            ("TYPE", ".spec.type"),
            ("CLUSTER-IP", ".spec.clusterIP"),
            ("PORTS", ".spec.ports[0].port"),
        ],
        "Deployment" | "StatefulSet" | "ReplicaSet" | "DaemonSet" => vec![
            ("READY", ".status.readyReplicas"),
            ("UP-TO-DATE", ".status.updatedReplicas"),
            ("AVAILABLE", ".status.availableReplicas"),
        ],
        "Node" => vec![
            ("VERSION", ".status.nodeInfo.kubeletVersion"),
            ("CPU", ".status.capacity.cpu"),
            ("MEMORY", ".status.capacity.memory"),
        ],
        _ => vec![("UID", ".metadata.uid"), ("LABELS", ".metadata.labels")],
    };
    definitions
        .into_iter()
        .map(|(name, path)| ResourceColumnView {
            name: name.into(),
            path: path.into(),
            namespace: None,
            width: None,
            align: None,
            hidden: false,
            wide: true,
            always_visible: false,
        })
        .collect()
}

fn pad_column(value: &str, width: usize, align: Option<&str>) -> String {
    let value = value.chars().take(width).collect::<String>();
    let padding = width.saturating_sub(value.chars().count());
    match align.unwrap_or("left") {
        "right" => format!("{}{}", " ".repeat(padding), value),
        "center" => {
            let left = padding / 2;
            format!(
                "{}{}{}",
                " ".repeat(left),
                value,
                " ".repeat(padding - left)
            )
        }
        _ => format!("{}{}", value, " ".repeat(padding)),
    }
}

fn json_column_value(item: &serde_json::Value, path: &str) -> String {
    let mut value = item;
    for component in path.trim_start_matches('.').split('.') {
        if component.is_empty() {
            return "-".into();
        }
        let field_end = component.find('[').unwrap_or(component.len());
        if field_end > 0 {
            let Some(next) = value.get(&component[..field_end]) else {
                return "-".into();
            };
            value = next;
        }
        let mut rest = &component[field_end..];
        while !rest.is_empty() {
            let Some(end) = rest.find(']') else {
                return "-".into();
            };
            let Ok(index) = rest[1..end].parse::<usize>() else {
                return "-".into();
            };
            let Some(next) = value.get(index) else {
                return "-".into();
            };
            value = next;
            rest = &rest[end + 1..];
        }
    }
    match value {
        serde_json::Value::Null => "-".into(),
        serde_json::Value::String(value) => value.clone(),
        serde_json::Value::Number(value) => value.to_string(),
        serde_json::Value::Bool(value) => value.to_string(),
        value => serde_json::to_string(value).unwrap_or_else(|_| "-".into()),
    }
}

fn sort_resources(
    mut items: Vec<serde_json::Value>,
    path: &str,
) -> CliResult<Vec<serde_json::Value>> {
    let path = path.strip_prefix('.').unwrap_or(path);
    let segments = path.split('.').collect::<Vec<_>>();
    if segments.is_empty() || segments.iter().any(|segment| segment.is_empty()) {
        return Err("--sort-by 需要有效的 JSON 字段路径，例如 .metadata.name。".into());
    }
    items.sort_by(|left, right| {
        let key = |item: &serde_json::Value| {
            json_value_at_path(item, &segments).and_then(|value| match value {
                serde_json::Value::String(value) => Some(value.clone()),
                serde_json::Value::Number(value) => Some(value.to_string()),
                serde_json::Value::Bool(value) => Some(value.to_string()),
                _ => None,
            })
        };
        match (key(left), key(right)) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(left), Some(right)) => left.cmp(&right),
        }
    });
    Ok(items)
}

fn json_value_at_path<'a>(
    item: &'a serde_json::Value,
    segments: &[&str],
) -> Option<&'a serde_json::Value> {
    segments
        .iter()
        .try_fold(item, |value, segment| value.get(*segment))
}

fn cpu_quantity_millicores(value: &str) -> Option<u128> {
    let (number, multiplier) = if let Some(number) = value.strip_suffix('m') {
        (number, 0.001)
    } else if let Some(number) = value.strip_suffix('u') {
        (number, 0.000_001)
    } else if let Some(number) = value.strip_suffix('n') {
        (number, 0.000_000_001)
    } else {
        (value, 1.0)
    };
    let cores = number.parse::<f64>().ok()? * multiplier;
    (cores.is_finite() && cores >= 0.0).then_some((cores * 1000.0).ceil() as u128)
}

fn memory_quantity_bytes(value: &str) -> Option<u128> {
    let binary = [
        ("Ki", 1u128 << 10),
        ("Mi", 1u128 << 20),
        ("Gi", 1u128 << 30),
        ("Ti", 1u128 << 40),
        ("Pi", 1u128 << 50),
        ("Ei", 1u128 << 60),
    ];
    let decimal = [
        ("k", 1_000u128),
        ("K", 1_000u128),
        ("M", 1_000_000u128),
        ("G", 1_000_000_000u128),
        ("T", 1_000_000_000_000u128),
        ("P", 1_000_000_000_000_000u128),
        ("E", 1_000_000_000_000_000_000u128),
    ];
    let (number, multiplier) = binary
        .iter()
        .find_map(|(suffix, multiplier)| {
            value
                .strip_suffix(suffix)
                .map(|number| (number, *multiplier as f64))
        })
        .or_else(|| {
            decimal.iter().find_map(|(suffix, multiplier)| {
                value
                    .strip_suffix(suffix)
                    .map(|number| (number, *multiplier as f64))
            })
        })
        .unwrap_or((value, 1.0));
    let bytes = number.parse::<f64>().ok()? * multiplier;
    (bytes.is_finite() && bytes >= 0.0).then_some(bytes.ceil() as u128)
}

fn format_cpu_millicores(value: &str) -> String {
    cpu_quantity_millicores(value)
        .map(|quantity| format!("{quantity}m"))
        .unwrap_or_else(|| "-".into())
}

fn format_memory_bytes(value: &str) -> String {
    memory_quantity_bytes(value)
        .map(|quantity| format!("{}Mi", quantity.div_ceil(1 << 20)))
        .unwrap_or_else(|| "-".into())
}

fn sum_container_quantities(
    containers: &[serde_json::Value],
    field: &str,
    parse: fn(&str) -> Option<u128>,
) -> Option<u128> {
    if containers.is_empty() {
        return None;
    }
    containers.iter().try_fold(0u128, |sum, container| {
        sum.checked_add(parse(container["usage"][field].as_str()?)?)
    })
}

fn print_top_metrics(
    resource: &str,
    items: &[serde_json::Value],
    containers: bool,
) -> CliResult<()> {
    match resource {
        "nodes" => {
            println!("NAME\tCPU(cores)\tMEMORY(bytes)");
            for item in items {
                println!(
                    "{}\t{}\t{}",
                    item["metadata"]["name"].as_str().unwrap_or("?"),
                    item["usage"]["cpu"]
                        .as_str()
                        .map(format_cpu_millicores)
                        .unwrap_or_else(|| "-".into()),
                    item["usage"]["memory"]
                        .as_str()
                        .map(format_memory_bytes)
                        .unwrap_or_else(|| "-".into()),
                );
            }
        }
        "pods" if containers => {
            println!("NAMESPACE\tPOD\tCONTAINER\tCPU(cores)\tMEMORY(bytes)");
            for item in items {
                let metadata = &item["metadata"];
                let namespace = metadata["namespace"].as_str().unwrap_or("-");
                let pod = metadata["name"].as_str().unwrap_or("?");
                if let Some(entries) = item["containers"].as_array() {
                    for container in entries {
                        println!(
                            "{namespace}\t{pod}\t{}\t{}\t{}",
                            container["name"].as_str().unwrap_or("?"),
                            container["usage"]["cpu"]
                                .as_str()
                                .map(format_cpu_millicores)
                                .unwrap_or_else(|| "-".into()),
                            container["usage"]["memory"]
                                .as_str()
                                .map(format_memory_bytes)
                                .unwrap_or_else(|| "-".into()),
                        );
                    }
                }
            }
        }
        "pods" => {
            println!("NAME\tNAMESPACE\tCPU(cores)\tMEMORY(bytes)");
            for item in items {
                let metadata = &item["metadata"];
                let entries = item["containers"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let cpu = sum_container_quantities(entries, "cpu", cpu_quantity_millicores)
                    .map(|quantity| format!("{quantity}m"))
                    .unwrap_or_else(|| "-".into());
                let memory = sum_container_quantities(entries, "memory", memory_quantity_bytes)
                    .map(|quantity| format!("{}Mi", quantity.div_ceil(1 << 20)))
                    .unwrap_or_else(|| "-".into());
                println!(
                    "{}\t{}\t{cpu}\t{memory}",
                    metadata["name"].as_str().unwrap_or("?"),
                    metadata["namespace"].as_str().unwrap_or("-"),
                );
            }
        }
        _ => return Err("top only supports nodes or pods.".into()),
    }
    Ok(())
}

async fn watch_resource_stream(
    response: reqwest::Response,
    output: &str,
    columns: &[ResourceColumnView],
) -> CliResult<Option<String>> {
    let mut chunks = response.bytes_stream();
    let mut pending = Vec::new();
    let mut cursor = None;
    let mut header = false;
    while let Some(chunk) = chunks.next().await {
        pending.extend_from_slice(&chunk?);
        while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
            let line = pending.drain(..=newline).collect::<Vec<_>>();
            let line = &line[..line.len().saturating_sub(1)];
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let event: serde_json::Value = serde_json::from_slice(line)?;
            if event["type"] == "ERROR" {
                return Err(event["object"]["message"]
                    .as_str()
                    .unwrap_or("Kubernetes watch returned an error.")
                    .to_owned()
                    .into());
            }
            if let Some(version) = event["object"]["metadata"]["resourceVersion"].as_str() {
                cursor = Some(version.to_owned());
            }
            if event["type"] == "BOOKMARK" {
                continue;
            }
            print_watch_event(&event, output, columns, &mut header)?;
        }
    }
    if !pending.iter().all(u8::is_ascii_whitespace) {
        let event: serde_json::Value = serde_json::from_slice(&pending)?;
        if event["type"] == "ERROR" {
            return Err(event["object"]["message"]
                .as_str()
                .unwrap_or("Kubernetes watch returned an error.")
                .to_owned()
                .into());
        }
        if let Some(version) = event["object"]["metadata"]["resourceVersion"].as_str() {
            cursor = Some(version.to_owned());
        }
        if event["type"] != "BOOKMARK" {
            print_watch_event(&event, output, columns, &mut header)?;
        }
    }
    Ok(cursor)
}

fn print_watch_event(
    event: &serde_json::Value,
    output: &str,
    columns: &[ResourceColumnView],
    header: &mut bool,
) -> CliResult<()> {
    match output {
        "json" => println!("{}", serde_json::to_string(event)?),
        "yaml" => print!("{}", yaml_serde::to_string(event)?),
        _ => {
            let rendered = render_resource_table(
                std::slice::from_ref(&event["object"]),
                columns,
                output == "wide",
            );
            let mut lines = rendered.lines();
            if let Some(columns) = lines.next()
                && !*header
            {
                println!("TYPE\t{columns}");
                *header = true;
            }
            if let Some(values) = lines.next() {
                println!("{}\t{values}", event["type"].as_str().unwrap_or("EVENT"));
            }
        }
    }
    Ok(())
}

fn print_resource(item: &serde_json::Value, output: &str) -> CliResult<()> {
    print_resource_with_columns(item, output, &[])
}

fn print_resource_with_columns(
    item: &serde_json::Value,
    output: &str,
    columns: &[ResourceColumnView],
) -> CliResult<()> {
    match output {
        "json" | "yaml" => println!("{}", render_resource(item, output)?),
        _ => print_resources_with_columns(std::slice::from_ref(item), output, columns)?,
    }
    Ok(())
}

fn print_xray(response: &XRayResponseView) {
    let root_namespace = response
        .root
        .namespace
        .as_deref()
        .map(|namespace| format!(" ({namespace})"))
        .unwrap_or_default();
    println!(
        "{}/{}{}",
        response.root.kind, response.root.name, root_namespace
    );
    for node in &response.related {
        let namespace = node
            .namespace
            .as_deref()
            .map(|namespace| format!(" ({namespace})"))
            .unwrap_or_default();
        println!(
            "{}└─ {} → {}/{}{}",
            "  ".repeat(usize::from(node.depth)),
            node.relation,
            node.kind,
            node.name,
            namespace
        );
    }
    for warning in &response.warnings {
        eprintln!("warning: {warning}");
    }
}

fn print_pulses(response: &PulseResponseView) {
    println!("Cluster Pulses");
    if let Some(nodes) = &response.nodes {
        println!(
            "Nodes: Ready {}/{}; unschedulable {}",
            nodes.ready, nodes.total, nodes.unschedulable
        );
    }
    if let Some(pods) = &response.pods {
        println!(
            "Pods: Running {}; Pending {}; Failed {}; Succeeded {}; Unknown {}; Total {}",
            pods.running, pods.pending, pods.failed, pods.succeeded, pods.unknown, pods.total
        );
    }
    for workload in &response.workloads {
        println!(
            "{}: Ready {}/{}; unavailable {}; objects {}",
            workload.kind, workload.ready, workload.desired, workload.unavailable, workload.total
        );
    }
    for warning in &response.warnings {
        eprintln!("warning: {warning}");
    }
}

fn print_access_review(response: &AccessReviewResponseView) {
    println!("{}", if response.allowed { "yes" } else { "no" });
    if let Some(reason) = response.reason.as_deref().filter(|value| !value.is_empty()) {
        println!("Reason: {reason}");
    }
    if let Some(error) = response
        .evaluation_error
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        eprintln!("Evaluation error: {error}");
    }
    if response.denied {
        println!("Explicitly denied by an authorizer.");
    }
}

fn print_access_rules(namespace: &str, response: &AccessRulesResponseView) {
    println!("Effective Kubernetes rules in namespace {namespace}");
    for rule in &response.resource_rules {
        let resource_names = if rule.resource_names.is_empty() {
            "*".to_owned()
        } else {
            rule.resource_names.join(",")
        };
        println!(
            "verbs={} apiGroups={} resources={} resourceNames={}",
            rule.verbs.join(","),
            rule.api_groups.join(","),
            rule.resources.join(","),
            resource_names,
        );
    }
    for rule in &response.non_resource_rules {
        println!(
            "nonResourceURLs={} verbs={}",
            rule.non_resource_urls.join(","),
            rule.verbs.join(","),
        );
    }
    if response.incomplete {
        eprintln!("warning: Kubernetes reported an incomplete rule set.");
    }
    if let Some(error) = response
        .evaluation_error
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        eprintln!("warning: {error}");
    }
}

fn describe_resource(item: &serde_json::Value, events: &[serde_json::Value]) -> CliResult<String> {
    let metadata = &item["metadata"];
    let name = metadata["name"].as_str().unwrap_or("?");
    let namespace = metadata["namespace"].as_str().unwrap_or("-");
    let kind = item["kind"].as_str().unwrap_or("Resource");
    let api_version = item["apiVersion"].as_str().unwrap_or("?");
    let uid = metadata["uid"].as_str().unwrap_or("-");
    let created = metadata["creationTimestamp"].as_str().unwrap_or("-");
    let labels = serde_json::to_string(&metadata["labels"])?;
    let annotations = serde_json::to_string(&metadata["annotations"])?;
    let spec = if item["spec"].is_null() {
        "-".to_owned()
    } else {
        serde_json::to_string_pretty(&item["spec"])?
    };
    let status = if item["status"].is_null() {
        "-".to_owned()
    } else {
        serde_json::to_string_pretty(&item["status"])?
    };
    let mut output = format!(
        "Name:       {name}\nNamespace:  {namespace}\nKind:       {kind}\nAPI Version:{api_version}\nUID:        {uid}\nCreated:    {created}\nLabels:     {labels}\nAnnotations:{annotations}\n\nSpec:\n{spec}\n\nStatus:\n{status}\n\nEvents:\n"
    );
    if events.is_empty() {
        output.push_str("  <none>\n");
    } else {
        for event in events {
            let event_type = event["type"].as_str().unwrap_or("Normal");
            let reason = event["reason"].as_str().unwrap_or("-");
            let message = event["message"]
                .as_str()
                .or_else(|| event["note"].as_str())
                .unwrap_or("");
            let age = event["lastTimestamp"]
                .as_str()
                .or_else(|| event["eventTime"].as_str())
                .unwrap_or("-");
            output.push_str(&format!("  {event_type}\t{reason}\t{age}\t{message}\n"));
        }
    }
    Ok(output)
}

fn render_resource(item: &serde_json::Value, output: &str) -> CliResult<String> {
    match output {
        "json" => Ok(serde_json::to_string_pretty(item)?),
        "yaml" => Ok(yaml_serde::to_string(item)?),
        _ => Err(format!("unsupported single resource output: {output}").into()),
    }
}

fn encode_path(value: &str) -> String {
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
}

async fn checked_json<T: for<'de> Deserialize<'de>>(response: reqwest::Response) -> CliResult<T> {
    let status = response.status();
    let bytes = response.bytes().await?;
    if !status.is_success() {
        let message = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|body| body["error"]["message"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(format!("API request failed: {message}").into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

mod auth {
    use super::*;

    #[derive(Clone, Deserialize, Serialize)]
    struct StoredToken {
        access_token: String,
        refresh_token: Option<String>,
        expires_at: u64,
    }

    #[derive(Deserialize)]
    struct Metadata {
        device_authorization_endpoint: Option<String>,
        token_endpoint: String,
    }

    #[derive(Deserialize)]
    struct DeviceAuthorization {
        device_code: String,
        user_code: String,
        verification_uri: String,
        verification_uri_complete: Option<String>,
        expires_in: u64,
        interval: Option<u64>,
    }

    #[derive(Deserialize)]
    struct TokenReply {
        access_token: String,
        refresh_token: Option<String>,
        expires_in: u64,
    }

    #[derive(Deserialize)]
    struct TokenError {
        error: String,
        error_description: Option<String>,
    }

    async fn metadata() -> CliResult<(Client, Metadata, String)> {
        let issuer = env::var("OIDC_ISSUER_URL")
            .map_err(|_| "OIDC_ISSUER_URL is required for `mini-ai login`")?;
        let issuer_url = url::Url::parse(issuer.trim_end_matches('/'))?;
        if issuer_url.scheme() != "https"
            && !(issuer_url.scheme() == "http"
                && matches!(
                    issuer_url.host_str(),
                    Some("localhost" | "127.0.0.1" | "[::1]")
                ))
        {
            return Err("OIDC_ISSUER_URL must use HTTPS except for localhost.".into());
        }
        let client_id = env::var("OIDC_CLI_CLIENT_ID")
            .map_err(|_| "OIDC_CLI_CLIENT_ID is required for `mini-ai login`")?;
        let discovery = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let http = Client::builder().timeout(Duration::from_secs(15)).build()?;
        let value = http
            .get(discovery)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok((http, value, client_id))
    }

    pub async fn login() -> CliResult<()> {
        let (http, metadata, client_id) = metadata().await?;
        let endpoint = metadata
            .device_authorization_endpoint
            .ok_or("OIDC provider does not publish device_authorization_endpoint")?;
        let response = http
            .post(endpoint)
            .form(&[
                ("client_id", client_id.as_str()),
                ("scope", "openid profile"),
            ])
            .send()
            .await?
            .error_for_status()?
            .json::<DeviceAuthorization>()
            .await?;
        println!(
            "Open {}",
            response
                .verification_uri_complete
                .as_deref()
                .unwrap_or(&response.verification_uri)
        );
        println!("Enter code: {}", response.user_code);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(response.expires_in);
        let mut interval = Duration::from_secs(response.interval.unwrap_or(5).max(1));
        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err("Device login expired. Run `mini-ai login` again.".into());
            }
            tokio::time::sleep(interval).await;
            let result = http
                .post(&metadata.token_endpoint)
                .form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", response.device_code.as_str()),
                    ("client_id", client_id.as_str()),
                ])
                .send()
                .await?;
            if result.status().is_success() {
                save_reply(result.json().await?).await?;
                println!("Login complete.");
                return Ok(());
            }
            let error: TokenError = result.json().await?;
            match error.error.as_str() {
                "authorization_pending" => {}
                "slow_down" => interval += Duration::from_secs(5),
                "access_denied" => return Err("Login was denied in the browser.".into()),
                "expired_token" => {
                    return Err("Device login expired. Run `mini-ai login` again.".into());
                }
                _ => return Err(error.error_description.unwrap_or(error.error).into()),
            }
        }
    }

    pub async fn access_token() -> CliResult<String> {
        if let Ok(token) = env::var("MINI_AI_ACCESS_TOKEN")
            && !token.trim().is_empty()
        {
            return Ok(token);
        }
        let path = token_path()?;
        let bytes = fs::read(&path).map_err(|_| "Run `mini-ai login` before using the API.")?;
        let mut token: StoredToken = serde_json::from_slice(&bytes)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        if token.expires_at > now + 30 {
            return Ok(token.access_token);
        }
        let Some(refresh) = token.refresh_token.clone() else {
            return Err("CLI access token expired. Run `mini-ai login` again.".into());
        };
        let (http, metadata, client_id) = metadata().await?;
        let response = http
            .post(&metadata.token_endpoint)
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh.as_str()),
                ("client_id", client_id.as_str()),
            ])
            .send()
            .await?;
        if !response.status().is_success() {
            return Err("CLI refresh token expired. Run `mini-ai login` again.".into());
        }
        let next: TokenReply = response.json().await?;
        token.access_token = next.access_token;
        if next.refresh_token.is_some() {
            token.refresh_token = next.refresh_token;
        }
        token.expires_at = now.saturating_add(next.expires_in);
        save_stored_token(token.clone()).await?;
        Ok(token.access_token)
    }

    pub fn logout() -> CliResult<()> {
        let path = token_path()?;
        match fs::remove_file(path) {
            Ok(()) => println!("Logged out."),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                println!("No saved CLI token.")
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    async fn save_reply(reply: TokenReply) -> CliResult<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        save_stored_token(StoredToken {
            access_token: reply.access_token,
            refresh_token: reply.refresh_token,
            expires_at: now.saturating_add(reply.expires_in),
        })
        .await
    }

    async fn save_stored_token(token: StoredToken) -> CliResult<()> {
        let path = token_path()?;
        let parent = path.parent().ok_or("invalid CLI config path")?;
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        }
        let bytes = serde_json::to_vec(&token)?;
        write_private(&path, &bytes)?;
        Ok(())
    }

    fn write_private(path: &std::path::Path, bytes: &[u8]) -> CliResult<()> {
        use std::io::Write;
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        file.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    fn token_path() -> CliResult<PathBuf> {
        if let Some(path) = env::var_os("MINI_AI_TOKEN_FILE") {
            return Ok(path.into());
        }
        let root = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .ok_or("Set HOME or XDG_CONFIG_HOME to store CLI credentials.")?;
        Ok(root.join("mini-ai-platform").join("tokens.json"))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::{
        ApiResourceView, Command, RemoteCommandMode, ResourceColumnView, RolloutRevision,
        TaskSortField, TaskSortOrder, apply_priority_class_yaml, copy_manifest_yaml,
        cpu_quantity_millicores, cronjob_job_manifest, editable_manifest_yaml, editor_argv,
        find_resource, memory_quantity_bytes, parse_args, parse_port_mapping, port_forward_url,
        remote_command_url, render_resource, render_resource_table, restart_manifest, rfc3339_now,
        rollout_revisions, rollout_undo_manifest, scale_manifest, select_rollout_undo_revision,
        sum_container_quantities, triggered_job_name,
    };

    #[test]
    fn task_list_parser_carries_filters_and_bounded_cursor_options() {
        let command = parse_args([
            "tasks",
            "list",
            "--cluster",
            "prod",
            "--status",
            "running",
            "--name",
            "trainer",
            "--node-id",
            "gpu-2",
            "--resource-name",
            "nvidia.com/gpu",
            "--model",
            "A100",
            "--created-after",
            "2026-12-20T00:00:00Z",
            "--created-before",
            "2026-12-22T00:00:00Z",
            "--sort",
            "priority",
            "--order",
            "asc",
            "--limit",
            "7",
            "--json",
        ])
        .unwrap();
        assert!(
            matches!(command, Command::TaskList { cluster, query, json: true }
            if cluster == "prod" && query.status.as_deref() == Some("RUNNING")
            && query.name.as_deref() == Some("trainer") && query.node_id.as_deref() == Some("gpu-2")
            && query.resource_name.as_deref() == Some("nvidia.com/gpu") && query.model.as_deref() == Some("A100")
            && query.sort == TaskSortField::Priority && query.order == TaskSortOrder::Asc && query.limit == 7
            && query.created_after_ms.is_some() && query.created_before_ms.is_some())
        );
    }

    #[test]
    fn task_list_parser_rejects_invalid_sort_range_and_cursor() {
        assert!(parse_args(["tasks", "list", "--cluster", "prod", "--sort", "sql"]).is_err());
        assert!(parse_args(["tasks", "list", "--cluster", "prod", "--limit", "101"]).is_err());
        assert!(
            parse_args([
                "tasks",
                "list",
                "--cluster",
                "prod",
                "--created-after",
                "2026-12-23T00:00:00Z",
                "--created-before",
                "2026-12-22T00:00:00Z"
            ])
            .is_err()
        );
        assert!(parse_args(["tasks", "list", "--cluster", "prod", "--cursor", "broken"]).is_err());
    }

    #[test]
    fn task_describe_parser_requires_uuid_and_supports_json() {
        let id = "8d85a735-c266-4f51-8a20-1fc30027c7af";
        assert!(
            matches!(parse_args(["tasks", "describe", id, "--cluster", "prod", "--json"]).unwrap(),
            Command::TaskDescribe { cluster, task, json: true } if cluster == "prod" && task.to_string() == id)
        );
        assert!(parse_args(["tasks", "describe", "bad", "--cluster", "prod"]).is_err());
    }

    #[test]
    fn parses_yaml_submission_with_cluster_and_request_id() {
        let command = parse_args([
            "submit",
            "--cluster",
            "kind-console",
            "--file",
            "deployment.yaml",
            "--request-id",
            "8d85a735-c266-4f51-8a20-1fc30027c7af",
        ])
        .unwrap();
        assert!(matches!(
            command,
            Command::Submit {
                cluster,
                file,
                request_id: Some(_),
                priority_class_name: None,
                priority: 0,
                name: None,
                gpu_count: None,
                ..
            } if cluster == "kind-console" && file.as_deref() == Some(Path::new("deployment.yaml"))
        ));
    }

    #[test]
    fn parses_priority_class_for_yaml_submission() {
        let command = parse_args([
            "submit",
            "--cluster",
            "kind-console",
            "--file",
            "job.yaml",
            "--priority-class",
            "high-priority",
        ])
        .unwrap();
        assert!(matches!(
            command,
            Command::Submit { priority_class_name: Some(name), .. } if name == "high-priority"
        ));
    }

    #[test]
    fn parses_simulated_submit_priority_and_rejects_invalid_modes() {
        let command = parse_args([
            "submit",
            "--cluster",
            "simulation",
            "--name",
            "train",
            "--gpu-count",
            "2",
            "--priority",
            "9",
        ])
        .unwrap();
        assert!(matches!(
            command,
            Command::Submit { name: Some(name), gpu_count: Some(2), priority: 9, file: None, .. }
                if name == "train"
        ));
        assert!(
            parse_args([
                "submit",
                "--cluster",
                "simulation",
                "--name",
                "train",
                "--gpu-count",
                "1",
                "--priority",
                "101",
            ])
            .is_err()
        );
        assert!(
            parse_args([
                "submit",
                "--cluster",
                "simulation",
                "--name",
                "train",
                "--file",
                "job.yaml",
            ])
            .is_err()
        );
    }

    #[test]
    fn parses_bounded_runtime_estimate_for_simulated_submit() {
        let command = parse_args([
            "submit",
            "--cluster",
            "simulation",
            "--name",
            "train",
            "--gpu-count",
            "2",
            "--runtime-estimate-ms",
            "18000",
        ])
        .unwrap();
        assert!(matches!(
            command,
            Command::Submit {
                runtime_estimate_ms: Some(18_000),
                ..
            }
        ));
        assert!(
            parse_args([
                "submit",
                "--cluster",
                "simulation",
                "--file",
                "job.yaml",
                "--runtime-estimate-ms",
                "18000",
            ])
            .is_err()
        );
        assert!(
            parse_args([
                "submit",
                "--cluster",
                "simulation",
                "--name",
                "train",
                "--gpu-count",
                "1",
                "--runtime-estimate-ms",
                "0",
            ])
            .is_err()
        );
    }

    #[test]
    fn parses_simulated_node_failure_retry_policy() {
        let command = parse_args([
            "submit",
            "--cluster",
            "simulation",
            "--name",
            "retry-me",
            "--gpu-count",
            "1",
            "--retry-on-node-failure",
        ])
        .unwrap();
        assert!(matches!(
            command,
            Command::Submit {
                retry_on_node_failure: true,
                file: None,
                ..
            }
        ));
        assert!(
            parse_args([
                "submit",
                "--cluster",
                "real",
                "--file",
                "job.yaml",
                "--retry-on-node-failure",
            ])
            .is_err()
        );
    }

    #[test]
    fn parses_simulated_accelerator_constraints() {
        let command = parse_args([
            "submit",
            "--cluster",
            "simulation",
            "--name",
            "train",
            "--gpu-count",
            "2",
            "--resource-name",
            "vendor.test/gpu",
            "--model",
            "A100",
            "--min-memory-mib",
            "40960",
            "--node-selector",
            "topology=west,zone=one",
        ])
        .unwrap();
        assert!(matches!(
            command,
            Command::Submit {
                resource_name: Some(resource),
                model: Some(model),
                min_memory_mib: Some(40960),
                required_labels,
                ..
            } if resource == "vendor.test/gpu"
                && model == "A100"
                && required_labels == BTreeMap::from([
                    ("topology".to_owned(), "west".to_owned()),
                    ("zone".to_owned(), "one".to_owned()),
                ])
        ));
        assert!(
            parse_args([
                "submit",
                "--cluster",
                "simulation",
                "--name",
                "train",
                "--gpu-count",
                "1",
                "--node-selector",
                "zone=west,zone=east",
            ])
            .is_err()
        );
    }

    #[test]
    fn cli_priority_class_is_applied_to_the_pod_template() {
        let yaml = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: server\nspec:\n  template:\n    spec:\n      containers: []\n";
        let rendered = apply_priority_class_yaml(yaml, "high-priority").unwrap();
        let parsed: yaml_serde::Value = yaml_serde::from_str(&rendered).unwrap();
        let value = serde_json::to_value(parsed).unwrap();
        assert_eq!(
            value["spec"]["template"]["spec"]["priorityClassName"],
            "high-priority"
        );
    }

    #[test]
    fn parses_task_status_lookup() {
        let command = parse_args([
            "status",
            "--cluster",
            "kind-console",
            "--task",
            "8d85a735-c266-4f51-8a20-1fc30027c7af",
        ])
        .unwrap();
        assert!(
            matches!(command, Command::Status { cluster, task } if cluster == "kind-console" && task.to_string() == "8d85a735-c266-4f51-8a20-1fc30027c7af")
        );
    }

    #[test]
    fn parses_kubernetes_resource_query_with_namespace_and_selectors() {
        let command = parse_args([
            "get",
            "pods",
            "--cluster",
            "prod",
            "--namespace",
            "training",
            "--selector",
            "app=trainer",
            "--field-selector",
            "status.phase=Running",
            "--output",
            "yaml",
        ])
        .unwrap();
        assert!(matches!(command, Command::Get {
            cluster, resource, name: None, namespace, all_namespaces, label_selector, field_selector, sort_by, output, watch
        } if cluster == "prod" && resource == "pods" && namespace.as_deref() == Some("training")
            && !all_namespaces && label_selector.as_deref() == Some("app=trainer")
            && field_selector.as_deref() == Some("status.phase=Running") && sort_by.is_none() && output == "yaml" && !watch));
        assert!(matches!(
            parse_args(["get", "pods", "--cluster", "prod", "--sort-by", ".metadata.name"]).unwrap(),
            Command::Get { sort_by: Some(path), .. } if path == ".metadata.name"
        ));
        assert!(matches!(
            parse_args(["get", "pods", "--cluster", "prod", "-o", "wide"]).unwrap(),
            Command::Get { output, .. } if output == "wide"
        ));
        assert!(matches!(
            parse_args(["get", "pods", "--cluster", "prod", "-w"]).unwrap(),
            Command::Get { watch: true, .. }
        ));
        assert!(parse_args(["get", "pods", "trainer", "--cluster", "prod", "--watch"]).is_err());
    }

    #[test]
    fn sorts_resource_results_by_json_path_with_missing_values_last() {
        let items = vec![
            serde_json::json!({"metadata": {"name": "beta"}}),
            serde_json::json!({"metadata": {"name": "alpha"}}),
            serde_json::json!({"metadata": {}}),
        ];
        let sorted = super::sort_resources(items, ".metadata.name").unwrap();
        assert_eq!(sorted[0]["metadata"]["name"], "alpha");
        assert_eq!(sorted[1]["metadata"]["name"], "beta");
        assert!(sorted[2]["metadata"]["name"].is_null());
        assert!(super::sort_resources(Vec::new(), "metadata..name").is_err());
    }

    #[test]
    fn custom_resource_columns_render_json_paths_and_array_indexes() {
        let items = vec![serde_json::json!({
            "metadata": {"name": "trainer", "namespace": "gpu"},
            "spec": {"nodeName": "worker-a", "containers": [{"image": "trainer:v2"}]}
        })];
        let columns = vec![
            ResourceColumnView {
                name: "NAME".into(),
                path: ".metadata.name".into(),
                namespace: None,
                width: None,
                align: None,
                hidden: false,
                wide: false,
                always_visible: false,
            },
            ResourceColumnView {
                name: "NODE".into(),
                path: ".spec.nodeName".into(),
                namespace: None,
                width: None,
                align: None,
                hidden: false,
                wide: false,
                always_visible: false,
            },
            ResourceColumnView {
                name: "IMAGE".into(),
                path: ".spec.containers[0].image".into(),
                namespace: None,
                width: None,
                align: None,
                hidden: false,
                wide: false,
                always_visible: false,
            },
        ];
        assert_eq!(
            render_resource_table(&items, &columns, false),
            "NAME\tNODE\tIMAGE\ntrainer\tworker-a\ttrainer:v2\n"
        );
    }

    #[test]
    fn custom_resource_columns_apply_width_alignment_and_visibility() {
        let items = vec![serde_json::json!({
            "metadata": {"name": "trainer"},
            "status": {"readyReplicas": 2},
            "data": {"token": "must-not-display"}
        })];
        let columns: Vec<ResourceColumnView> = serde_json::from_value(serde_json::json!([
            {"name": "GPU", "path": ".status.readyReplicas", "width": 6, "align": "right"},
            {"name": "TOKEN", "path": ".data.token", "hidden": true}
        ]))
        .unwrap();
        let output = render_resource_table(&items, &columns, false);
        assert_eq!(output, "   GPU\n     2\n");
        assert!(!output.contains("TOKEN"));
        assert!(!output.contains("must-not-display"));
    }

    #[test]
    fn custom_resource_columns_support_wide_only_and_always_visible_columns() {
        let items = vec![serde_json::json!({
            "metadata": {"name": "trainer", "labels": {"gpu": "4"}}
        })];
        let columns: Vec<ResourceColumnView> = serde_json::from_value(serde_json::json!([
            {"name": "NAME", "path": ".metadata.name"},
            {"name": "GPU", "path": ".metadata.labels.gpu", "wide": true},
            {"name": "PIN", "path": ".metadata.name", "wide": true, "always_visible": true}
        ]))
        .unwrap();
        assert_eq!(
            render_resource_table(&items, &columns, false),
            "NAME\tPIN\ntrainer\ttrainer\n"
        );
        assert_eq!(
            render_resource_table(&items, &columns, true),
            "NAME\tGPU\tPIN\tUID\tLABELS\ntrainer\t4\ttrainer\t-\t{\"gpu\":\"4\"}\n"
        );
    }

    #[test]
    fn default_wide_table_adds_pod_node_ip_and_restart_columns() {
        let items = vec![serde_json::json!({
            "kind": "Pod",
            "metadata": {"name": "trainer", "namespace": "training"},
            "spec": {"nodeName": "gpu-a"},
            "status": {
                "phase": "Running",
                "podIP": "10.0.0.7",
                "containerStatuses": [{"restartCount": 2}]
            }
        })];
        assert_eq!(
            render_resource_table(&items, &[], true),
            "NAME\tNAMESPACE\tSTATUS\tAGE\tNODE\tPOD-IP\tRESTARTS\ntrainer\ttraining\tRunning\t-\tgpu-a\t10.0.0.7\t2\n"
        );
    }

    #[test]
    fn selects_namespace_custom_columns_with_global_fallback() {
        let columns: Vec<ResourceColumnView> = serde_json::from_value(serde_json::json!([
            {"name": "NAME", "path": ".metadata.name"},
            {"name": "OWNER", "path": ".metadata.labels.owner", "namespace": "training"},
            {"name": "GPU", "path": ".metadata.labels.gpu", "namespace": "training"}
        ]))
        .unwrap();
        let training = super::select_resource_columns(&columns, Some("training"));
        assert_eq!(
            training
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["OWNER", "GPU"]
        );
        let other = super::select_resource_columns(&columns, Some("inference"));
        assert_eq!(
            other
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["NAME"]
        );
        let all_namespaces = super::select_resource_columns(&columns, None);
        assert_eq!(
            all_namespaces
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["NAME"]
        );
    }

    #[test]
    fn parses_pod_port_forward_with_loopback_defaults_and_context() {
        let result = parse_args([
            "port-forward",
            "pod/trainer-0",
            "18080:8080",
            "--context",
            "prod",
            "-n",
            "training",
        ]);
        assert!(result.is_ok(), "port-forward should parse: {result:?}");
        let parsed = format!("{:?}", result.unwrap());
        assert!(
            parsed.contains("PortForward"),
            "unexpected command: {parsed}"
        );
        assert!(
            parsed.contains("127.0.0.1"),
            "default bind must be loopback: {parsed}"
        );
        assert!(
            parsed.contains("18080") && parsed.contains("8080"),
            "ports missing: {parsed}"
        );
        assert!(
            parsed.contains("trainer-0") && parsed.contains("training") && parsed.contains("prod"),
            "target or context missing: {parsed}"
        );
    }

    #[test]
    fn rejects_invalid_port_forward_mapping() {
        assert!(parse_args(["port-forward", "trainer-0", "70000:8080"]).is_err());
        assert!(parse_args(["port-forward", "trainer-0", "18080:0"]).is_err());
        assert!(parse_args(["port-forward", "trainer-0", "not-a-port"]).is_err());
    }

    #[test]
    fn accepts_port_forward_short_and_ephemeral_local_port_forms() {
        assert_eq!(parse_port_mapping("8080"), Ok((8080, 8080)));
        assert_eq!(parse_port_mapping(":8080"), Ok((0, 8080)));
        let parsed = parse_args([
            "port-forward",
            "trainer-0",
            ":8080",
            "--cluster",
            "prod",
            "--address",
            "::1",
        ])
        .unwrap();
        assert!(matches!(
            parsed,
            Command::PortForward {
                local_port: 0,
                remote_port: 8080,
                address,
                ..
            } if address.is_loopback()
        ));
    }

    #[test]
    fn parses_service_port_forward_target() {
        let result = parse_args([
            "port-forward",
            "service/trainer-api",
            "18080:80",
            "--context",
            "prod",
            "-n",
            "training",
        ]);
        assert!(result.is_ok(), "service target should parse: {result:?}");
        let parsed = format!("{:?}", result.unwrap());
        assert!(
            parsed.contains("PortForward"),
            "unexpected command: {parsed}"
        );
        assert!(
            parsed.contains("trainer-api") && parsed.contains("service"),
            "service target missing: {parsed}"
        );
    }

    #[test]
    fn parses_workload_port_forward_targets() {
        for (target, resource) in [
            ("deployment/trainer-api", "deployments"),
            ("statefulset/worker-pool", "statefulsets"),
            ("daemonset/node-agent", "daemonsets"),
            ("replicaset/trainer-revision", "replicasets"),
        ] {
            let parsed = parse_args([
                "port-forward",
                target,
                "18080:8080",
                "--context",
                "prod",
                "-n",
                "training",
            ])
            .unwrap_or_else(|error| panic!("{target} should parse: {error}"));
            let debug = format!("{parsed:?}");
            assert!(
                debug.contains(resource),
                "{target} mapped incorrectly: {debug}"
            );
            assert!(
                debug.contains(target.split_once('/').unwrap().1),
                "target lost: {debug}"
            );
        }
    }

    #[test]
    fn parses_top_for_nodes_pods_and_container_metrics() {
        assert!(matches!(
            parse_args(["top", "nodes", "--cluster", "prod"]).unwrap(),
            Command::Top { resource, .. } if resource == "nodes"
        ));
        assert!(matches!(
            parse_args(["top", "pods", "--context", "prod", "-A", "--containers"]).unwrap(),
            Command::Top { resource, all_namespaces: true, containers: true, .. } if resource == "pods"
        ));
        assert!(parse_args(["top", "services", "--cluster", "prod"]).is_err());
        assert!(
            parse_args([
                "top",
                "nodes",
                "--cluster",
                "prod",
                "--namespace",
                "training"
            ])
            .is_err()
        );
    }

    #[test]
    fn parses_xray_for_a_named_resource_with_context_and_namespace() {
        let command = parse_args([
            "xray",
            "deployments",
            "trainer-api",
            "--context",
            "prod",
            "-n",
            "training",
            "--depth",
            "4",
        ])
        .unwrap();
        assert!(
            matches!(command, Command::XRay { cluster, resource, name, namespace, depth }
            if cluster == "prod" && resource == "deployments" && name == "trainer-api"
                && namespace.as_deref() == Some("training") && depth == 4)
        );
        assert!(parse_args(["xray", "pods", "pod", "--cluster", "prod", "--depth", "5"]).is_err());
        assert!(parse_args(["xray", "pods", "--context", "prod"]).is_err());
    }

    #[test]
    fn parses_used_by_for_a_named_resource_with_context_and_namespace() {
        assert!(matches!(
            parse_args([
                "used-by",
                "configmaps",
                "model-config",
                "--context",
                "prod",
                "-n",
                "training"
            ]).unwrap(),
            Command::UsedBy { cluster, resource, name, namespace }
                if cluster == "prod" && resource == "configmaps" && name == "model-config"
                    && namespace.as_deref() == Some("training")
        ));
        assert!(parse_args(["used-by", "configmaps", "--cluster", "prod"]).is_err());
    }

    #[test]
    fn parses_pulses_for_a_selected_cluster() {
        assert!(matches!(
            parse_args(["pulses", "--context", "prod"]).unwrap(),
            Command::Pulses { cluster } if cluster == "prod"
        ));
        assert!(parse_args(["pulses", "--context", "prod", "extra"]).is_err());
    }

    #[test]
    fn parses_can_i_resource_and_subresource_queries() {
        assert!(matches!(
            parse_args(["auth", "can-i", "get", "pods/log", "--context", "prod", "-n", "training", "--name", "trainer"]),
            Ok(Command::CanI { cluster, verb, resource, namespace, name })
                if cluster == "prod" && verb == "get" && resource == "pods/log"
                    && namespace.as_deref() == Some("training") && name.as_deref() == Some("trainer")
        ));
        assert!(
            parse_args([
                "auth",
                "can-i",
                "get",
                "pods/log/extra",
                "--context",
                "prod"
            ])
            .is_err()
        );
        assert!(parse_args(["auth", "can-i", "GET", "pods", "--context", "prod"]).is_ok());
        assert!(matches!(
            parse_args(["auth", "can-i", "--list", "--context", "prod", "-n", "training"]).unwrap(),
            Command::ListAccessRules { cluster, namespace }
                if cluster == "prod" && namespace.as_deref() == Some("training")
        ));
        assert!(
            parse_args([
                "auth",
                "can-i",
                "--list",
                "get",
                "pods",
                "--context",
                "prod"
            ])
            .is_err()
        );
    }

    #[test]
    fn formats_kubernetes_metric_quantities() {
        assert_eq!(cpu_quantity_millicores("750m"), Some(750));
        assert_eq!(cpu_quantity_millicores("2"), Some(2_000));
        assert_eq!(cpu_quantity_millicores("250u"), Some(1));
        assert_eq!(memory_quantity_bytes("1Gi"), Some(1_073_741_824));
        assert_eq!(memory_quantity_bytes("256Mi"), Some(268_435_456));
        assert_eq!(memory_quantity_bytes("500k"), Some(500_000));
        assert_eq!(cpu_quantity_millicores("broken"), None);
        assert_eq!(memory_quantity_bytes("badMi"), None);
    }

    #[test]
    fn sums_per_container_metrics_for_pod_totals() {
        let containers = vec![
            serde_json::json!({"usage":{"cpu":"100m","memory":"256Mi"}}),
            serde_json::json!({"usage":{"cpu":"50m","memory":"128Mi"}}),
        ];
        assert_eq!(
            sum_container_quantities(&containers, "cpu", cpu_quantity_millicores),
            Some(150)
        );
        assert_eq!(
            sum_container_quantities(&containers, "memory", memory_quantity_bytes),
            Some(402_653_184)
        );
    }

    #[test]
    fn builds_authenticated_port_forward_websocket_target() {
        let url = port_forward_url(
            "https://platform.example/",
            "prod-west",
            "pods",
            "training",
            "trainer-0",
            8080,
        )
        .unwrap();
        assert_eq!(url.scheme(), "wss");
        assert_eq!(
            url.path(),
            "/api/v1/clusters/prod%2Dwest/pods/training/trainer%2D0/port-forward/8080"
        );
    }

    #[test]
    fn parses_api_resources_and_all_namespaces_flag() {
        assert!(
            matches!(parse_args(["api-resources", "--cluster", "prod"]).unwrap(),
            Command::ApiResources { cluster } if cluster == "prod")
        );
        assert!(
            matches!(parse_args(["get", "deployments", "--cluster", "prod", "--all-namespaces"]).unwrap(),
            Command::Get { resource, all_namespaces: true, .. } if resource == "deployments")
        );
    }

    #[test]
    fn resolves_custom_discovery_short_names_as_resources() {
        let resources = vec![ApiResourceView {
            group: "core".into(),
            version: "v1".into(),
            resource: "pods".into(),
            kind: "Pod".into(),
            namespaced: true,
            short_names: vec!["po".into(), "pp".into()],
            verbs: vec!["get".into(), "list".into()],
            columns: vec![],
        }];
        let resolved = find_resource(&resources, "pp").unwrap();
        assert_eq!(resolved.resource, "pods");
        assert_eq!(resolved.kind, "Pod");
    }

    #[test]
    fn parses_version_and_info_commands() {
        assert!(matches!(parse_args(["version"]).unwrap(), Command::Version));
        assert!(matches!(
            parse_args(["--version"]).unwrap(),
            Command::Version
        ));
        assert!(matches!(parse_args(["info"]).unwrap(), Command::Info));
        assert!(parse_args(["info", "extra"]).is_err());
    }

    #[test]
    fn parses_apply_and_delete_resource_actions() {
        assert!(matches!(parse_args([
            "apply", "--cluster", "prod", "--file", "pod.yaml", "--namespace", "training"
        ]).unwrap(), Command::Apply { cluster, file, namespace }
            if cluster == "prod" && file == Path::new("pod.yaml") && namespace.as_deref() == Some("training")));
        assert!(matches!(parse_args([
            "delete", "pods", "trainer-7", "--cluster", "prod", "--namespace", "training"
        ]).unwrap(), Command::Delete { cluster, resource, names, namespace, yes: false }
            if cluster == "prod" && resource == "pods" && names == ["trainer-7"] && namespace.as_deref() == Some("training")));
        assert!(matches!(parse_args([
            "delete", "pods", "trainer-7", "trainer-8", "--context", "prod", "-n", "training", "-y"
        ]).unwrap(), Command::Delete { cluster, names, yes: true, .. }
            if cluster == "prod" && names == ["trainer-7", "trainer-8"]));
    }

    #[test]
    fn parses_edit_for_a_named_resource_with_context_and_namespace() {
        let command = parse_args([
            "edit",
            "deployments",
            "trainer-api",
            "--context",
            "prod",
            "-n",
            "training",
        ]);
        assert!(command.is_ok(), "edit should parse: {command:?}");
        let parsed = format!("{:?}", command.unwrap());
        assert!(parsed.contains("Edit"), "unexpected command: {parsed}");
        assert!(
            parsed.contains("prod")
                && parsed.contains("training")
                && parsed.contains("trainer-api")
        );
    }

    #[test]
    fn parses_editor_command_without_shell_execution_and_has_platform_defaults() {
        assert_eq!(
            editor_argv(Some("code --wait"), false).unwrap(),
            ["code", "--wait"]
        );
        assert_eq!(editor_argv(None, false).unwrap(), ["vi"]);
        assert_eq!(editor_argv(None, true).unwrap(), ["notepad.exe"]);
        assert!(editor_argv(Some("code '"), false).is_err());
    }

    #[test]
    fn edit_manifest_drops_server_managed_fields_and_keeps_user_fields() {
        let yaml = editable_manifest_yaml(&serde_json::json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {
                "name": "runtime-config",
                "namespace": "training",
                "uid": "server-uid",
                "resourceVersion": "17",
                "managedFields": [{"manager": "kube-controller-manager"}],
                "labels": {"team": "gpu"}
            },
            "data": {"mode": "before"},
            "status": {"observed": true}
        }))
        .unwrap();
        assert!(yaml.contains("mode: before"));
        assert!(yaml.contains("team: gpu"));
        assert!(!yaml.contains("server-uid"));
        assert!(!yaml.contains("resourceVersion"));
        assert!(!yaml.contains("managedFields"));
        assert!(!yaml.contains("status:"));
    }

    #[test]
    fn parses_copy_with_source_target_and_namespace() {
        let command = parse_args([
            "copy",
            "configmaps",
            "source-config",
            "target-config",
            "--context",
            "prod",
            "-n",
            "training",
        ]);
        assert!(command.is_ok(), "copy should parse: {command:?}");
        let parsed = format!("{:?}", command.unwrap());
        assert!(parsed.contains("Copy"), "unexpected command: {parsed}");
        assert!(parsed.contains("source-config") && parsed.contains("target-config"));
        assert!(parsed.contains("prod") && parsed.contains("training"));
    }

    #[test]
    fn parses_deployment_rollout_history_and_undo_revisions() {
        let history = parse_args([
            "rollout",
            "history",
            "deployments",
            "trainer-api",
            "--context",
            "prod",
            "-n",
            "training",
            "--revision",
            "2",
        ]);
        assert!(history.is_ok(), "history should parse: {history:?}");
        let history = format!("{:?}", history.unwrap());
        assert!(history.contains("RolloutHistory"));
        assert!(
            history.contains("trainer-api")
                && history.contains("training")
                && history.contains("2")
        );

        let undo = parse_args([
            "rollout",
            "undo",
            "deployments",
            "trainer-api",
            "--context",
            "prod",
            "--to-revision",
            "1",
        ]);
        assert!(undo.is_ok(), "undo should parse: {undo:?}");
        let undo = format!("{:?}", undo.unwrap());
        assert!(undo.contains("RolloutUndo"));
        assert!(undo.contains("trainer-api") && undo.contains("Some(1)"));
    }

    #[test]
    fn copy_manifest_uses_new_name_and_removes_server_managed_fields() {
        let yaml = copy_manifest_yaml(
            &serde_json::json!({
                "apiVersion": "v1",
                "kind": "ConfigMap",
                "metadata": {
                    "name": "source-config",
                    "namespace": "training",
                    "uid": "server-uid",
                    "resourceVersion": "17",
                    "managedFields": [{"manager": "kube-controller-manager"}],
                    "finalizers": ["cleanup.example.test"],
                    "ownerReferences": [{"name": "source-controller"}],
                    "labels": {"team": "gpu"}
                },
                "data": {"mode": "before"},
                "status": {"observed": true}
            }),
            "target-config",
        )
        .unwrap();
        assert!(yaml.contains("name: target-config"));
        assert!(yaml.contains("namespace: training"));
        assert!(yaml.contains("mode: before"));
        assert!(!yaml.contains("source-config"));
        assert!(!yaml.contains("server-uid"));
        assert!(!yaml.contains("resourceVersion"));
        assert!(!yaml.contains("managedFields"));
        assert!(!yaml.contains("finalizers"));
        assert!(!yaml.contains("ownerReferences"));
        assert!(!yaml.contains("status:"));
    }

    #[test]
    fn rollout_history_lists_only_owned_revisions_in_numeric_order() {
        let revisions = rollout_revisions(
            &[
                rollout_replica_set("rev-2", "2", "deploy-uid", "newer"),
                rollout_replica_set("unrelated", "8", "another-deploy", "other"),
                rollout_replica_set("rev-1", "1", "deploy-uid", "older"),
            ],
            "deploy-uid",
        );
        assert_eq!(
            revisions
                .iter()
                .map(|revision| revision.revision)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(revisions[0].name, "rev-1");
        assert_eq!(revisions[1].change_cause.as_deref(), Some("newer"));
    }

    #[test]
    fn rollout_undo_restores_a_revision_template_and_preserves_other_spec() {
        let deployment = serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": "trainer-api"},
            "spec": {
                "replicas": 3,
                "selector": {"matchLabels": {"app": "trainer"}},
                "template": {"metadata": {"labels": {"app": "trainer", "revision": "new"}}, "spec": {"containers": [{"image": "new:v2"}]}}
            }
        });
        let revision = RolloutRevision {
            revision: 1,
            name: "trainer-api-old".into(),
            change_cause: None,
            pod_template: serde_json::json!({
                "metadata": {"labels": {"app": "trainer", "revision": "old"}},
                "spec": {"containers": [{"image": "old:v1"}]}
            }),
        };
        let manifest = rollout_undo_manifest(&deployment, Some("training"), &revision).unwrap();
        assert_eq!(manifest["metadata"]["name"], "trainer-api");
        assert_eq!(manifest["metadata"]["namespace"], "training");
        assert_eq!(manifest["spec"]["replicas"], 3);
        assert_eq!(
            manifest["spec"]["selector"]["matchLabels"]["app"],
            "trainer"
        );
        assert_eq!(
            manifest["spec"]["template"]["metadata"]["labels"]["revision"],
            "old"
        );
    }

    #[test]
    fn rollout_undo_selects_explicit_or_previous_revision() {
        let revisions = rollout_revisions(
            &[
                rollout_replica_set("rev-1", "1", "deploy-uid", "old"),
                rollout_replica_set("rev-2", "2", "deploy-uid", "current"),
                rollout_replica_set("rev-3", "3", "deploy-uid", "newer"),
            ],
            "deploy-uid",
        );
        assert_eq!(
            select_rollout_undo_revision(&revisions, 3, None).map(|revision| revision.revision),
            Some(2)
        );
        assert_eq!(
            select_rollout_undo_revision(&revisions, 3, Some(0)).map(|revision| revision.revision),
            Some(2)
        );
        assert_eq!(
            select_rollout_undo_revision(&revisions, 3, Some(1)).map(|revision| revision.revision),
            Some(1)
        );
        assert_eq!(
            select_rollout_undo_revision(&revisions, 1, Some(9)).map(|revision| revision.revision),
            None
        );
    }

    fn rollout_replica_set(
        name: &str,
        revision: &str,
        owner_uid: &str,
        cause: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "metadata": {
                "name": name,
                "uid": format!("uid-{name}"),
                "annotations": {
                    "deployment.kubernetes.io/revision": revision,
                    "kubernetes.io/change-cause": cause
                },
                "ownerReferences": [{"kind": "Deployment", "uid": owner_uid, "controller": true}]
            },
            "spec": {"template": {"metadata": {"labels": {"app": "trainer"}}, "spec": {"containers": [{"image": cause}]}}}
        })
    }

    #[test]
    fn prints_a_named_resource_as_a_single_json_object() {
        let object = serde_json::json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": "console-config", "namespace": "training"},
            "data": {"owner": "cli-test"}
        });
        let rendered = render_resource(&object, "json").unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(parsed, object);
    }

    #[test]
    fn parses_events_and_resource_describe_commands() {
        assert!(matches!(parse_args([
            "events", "--context", "prod", "-n", "training", "--field-selector", "type=Warning"
        ]).unwrap(), Command::Events { cluster, namespace, all_namespaces: false, field_selector }
            if cluster == "prod" && namespace.as_deref() == Some("training")
                && field_selector.as_deref() == Some("type=Warning")));
        assert!(matches!(parse_args([
            "describe", "pods", "trainer-7", "--context", "prod", "-n", "training"
        ]).unwrap(), Command::Describe { cluster, resource, name, namespace }
            if cluster == "prod" && resource == "pods" && name == "trainer-7"
                && namespace.as_deref() == Some("training")));
    }

    #[test]
    fn parses_pod_logs_options_and_rejects_invalid_tail_counts() {
        assert!(matches!(parse_args([
            "logs", "trainer-7", "--context", "prod", "-n", "training", "--container", "worker", "--previous", "--timestamps", "--tail", "25"
        ]).unwrap(), Command::Logs { cluster, name, namespace, container, all_containers, previous, timestamps, tail_lines, follow }
            if cluster == "prod" && name == "trainer-7" && namespace.as_deref() == Some("training")
                && container.as_deref() == Some("worker") && !all_containers && previous && timestamps && tail_lines == Some(25) && !follow));
        assert!(matches!(
            parse_args(["logs", "trainer-7", "--cluster", "prod", "--all-containers"]).unwrap(),
            Command::Logs {
                all_containers: true,
                container: None,
                ..
            }
        ));
        assert!(
            parse_args([
                "logs",
                "trainer-7",
                "--cluster",
                "prod",
                "--all-containers",
                "--container",
                "worker"
            ])
            .is_err()
        );
        assert!(parse_args(["logs", "trainer-7", "--cluster", "prod", "--tail", "0"]).is_err());
        assert!(matches!(
            parse_args(["logs", "trainer-7", "--cluster", "prod", "-f"]).unwrap(),
            Command::Logs { follow: true, .. }
        ));
        assert!(
            parse_args([
                "logs",
                "trainer-7",
                "--cluster",
                "prod",
                "--previous",
                "--follow"
            ])
            .is_err()
        );
    }

    #[test]
    fn parses_scale_with_replicas_and_namespace() {
        assert!(matches!(parse_args([
            "scale", "deployments", "trainer", "--context", "prod", "-n", "training", "--replicas", "3"
        ]).unwrap(), Command::Scale { cluster, resource, name, namespace, replicas }
            if cluster == "prod" && resource == "deployments" && name == "trainer"
                && namespace.as_deref() == Some("training") && replicas == 3));
        assert!(matches!(parse_args([
            "scale", "statefulsets", "worker-pool", "--context", "prod", "-n", "training", "--replicas", "3"
        ]).unwrap(), Command::Scale { resource, .. } if resource == "statefulsets"));
    }

    #[test]
    fn parses_workload_restart() {
        assert!(matches!(parse_args([
            "restart", "deployments", "trainer", "--context", "prod", "-n", "training"
        ]).unwrap(), Command::Restart { cluster, resource, name, namespace }
            if cluster == "prod" && resource == "deployments" && name == "trainer"
                && namespace.as_deref() == Some("training")));
        assert!(matches!(parse_args([
            "restart", "daemonsets", "node-agent", "--context", "prod", "-n", "training"
        ]).unwrap(), Command::Restart { resource, .. } if resource == "daemonsets"));
    }

    #[test]
    fn parses_cronjob_trigger() {
        assert!(matches!(parse_args([
            "trigger", "cronjobs", "nightly", "--context", "prod", "-n", "training"
        ]).unwrap(), Command::Trigger { cluster, resource, name, namespace }
            if cluster == "prod" && resource == "cronjobs" && name == "nightly"
                && namespace.as_deref() == Some("training")));
    }

    #[test]
    fn parses_cordon_and_uncordon() {
        assert!(
            matches!(parse_args(["cordon", "worker-a", "--context", "prod"]).unwrap(),
            Command::NodeScheduling { cluster, name, unschedulable: true }
                if cluster == "prod" && name == "worker-a")
        );
        assert!(
            matches!(parse_args(["uncordon", "worker-a", "--context", "prod"]).unwrap(),
            Command::NodeScheduling { cluster, name, unschedulable: false }
                if cluster == "prod" && name == "worker-a")
        );
    }

    #[test]
    fn parses_exec_and_attach_with_terminal_options() {
        assert!(matches!(
            parse_args([
                "exec", "trainer-0", "--context", "prod", "-n", "training", "-c", "worker",
                "--stdin", "--tty", "--", "sh", "-c", "echo ready"
            ]).unwrap(),
            Command::Remote {
                mode: RemoteCommandMode::Exec,
                cluster,
                pod,
                namespace,
                container,
                command,
                stdin: true,
                tty: true,
            } if cluster == "prod" && pod == "trainer-0"
                && namespace.as_deref() == Some("training")
                && container.as_deref() == Some("worker")
                && command == ["sh", "-c", "echo ready"]
        ));
        assert!(matches!(
            parse_args(["attach", "trainer-0", "--cluster", "prod", "--stdin"]).unwrap(),
            Command::Remote {
                mode: RemoteCommandMode::Attach,
                stdin: true,
                tty: false,
                command,
                ..
            } if command.is_empty()
        ));
        assert!(parse_args(["exec", "trainer-0", "--cluster", "prod"]).is_err());
        assert!(
            parse_args([
                "exec",
                "trainer-0",
                "--cluster",
                "prod",
                "--tty",
                "--",
                "sh"
            ])
            .is_err()
        );
    }

    #[test]
    fn builds_remote_command_url_under_api_v1_and_preserves_command_arguments() {
        let url = remote_command_url(
            "https://console.example/",
            "prod-west",
            "team-a",
            "trainer-7",
            "exec",
            Some("worker"),
            &["/bin/sh".into(), "-c".into(), "echo hello world".into()],
            true,
            true,
        )
        .unwrap();
        assert_eq!(url.scheme(), "wss");
        assert_eq!(
            url.path(),
            "/api/v1/clusters/prod%2Dwest/pods/team%2Da/trainer%2D7/remote/exec"
        );
        let query = url.query_pairs().collect::<Vec<_>>();
        assert!(query.contains(&("container".into(), "worker".into())));
        assert!(query.contains(&(
            "command".into(),
            r#"["/bin/sh","-c","echo hello world"]"#.into()
        )));
        assert!(query.contains(&("stdin".into(), "true".into())));
        assert!(query.contains(&("tty".into(), "true".into())));
    }

    #[test]
    fn parses_node_drain_safety_flags() {
        assert!(matches!(
            parse_args([
                "drain",
                "worker-a",
                "--context",
                "prod",
                "--force",
                "--delete-emptydir-data"
            ])
            .unwrap(),
            Command::DrainNode {
                cluster,
                name,
                force: true,
                delete_emptydir_data: true,
            } if cluster == "prod" && name == "worker-a"
        ));
        assert!(matches!(
            parse_args(["drain", "worker-a", "--context", "prod"]).unwrap(),
            Command::DrainNode {
                force: false,
                delete_emptydir_data: false,
                ..
            }
        ));
    }

    #[test]
    fn builds_a_kubectl_compatible_restart_marker() {
        let definition = super::ApiResourceView {
            group: "apps".into(),
            version: "v1".into(),
            resource: "deployments".into(),
            kind: "Deployment".into(),
            namespaced: true,
            short_names: vec!["deploy".into()],
            verbs: vec!["patch".into()],
            columns: vec![],
        };
        let timestamp = rfc3339_now().unwrap();
        assert_eq!(timestamp.len(), 30);
        assert_eq!(&timestamp[4..5], "-");
        assert_eq!(timestamp.chars().last(), Some('Z'));
        let current_spec = serde_json::json!({
            "replicas": 1,
            "selector": {"matchLabels": {"app": "trainer"}},
            "template": {"metadata": {"labels": {"app": "trainer"}}, "spec": {"containers": [{"name": "api", "image": "trainer:v1"}]}}
        });
        let manifest = restart_manifest(
            &definition,
            "trainer",
            Some("training"),
            &current_spec,
            &timestamp,
        )
        .unwrap();
        assert_eq!(manifest["apiVersion"], "apps/v1");
        assert_eq!(manifest["metadata"]["namespace"], "training");
        assert_eq!(
            manifest["spec"]["selector"]["matchLabels"]["app"],
            "trainer"
        );
        assert_eq!(
            manifest["spec"]["template"]["spec"]["containers"][0]["image"],
            "trainer:v1"
        );
        assert_eq!(
            manifest["spec"]["template"]["metadata"]["annotations"]["kubectl.kubernetes.io/restartedAt"],
            timestamp
        );
        let scaled =
            scale_manifest(&definition, "trainer", Some("training"), &current_spec, 3).unwrap();
        assert_eq!(scaled["spec"]["replicas"], 3);
        assert_eq!(scaled["spec"]["selector"]["matchLabels"]["app"], "trainer");
        assert_eq!(
            scaled["spec"]["template"]["spec"]["containers"][0]["image"],
            "trainer:v1"
        );
    }

    #[test]
    fn builds_a_one_off_job_from_a_cronjob_template() {
        let cronjob = serde_json::json!({
            "apiVersion": "batch/v1",
            "metadata": {"name": "nightly", "uid": "cron-uid"},
            "spec": {"jobTemplate": {
                "metadata": {"labels": {"app": "nightly"}},
                "spec": {"template": {"spec": {"restartPolicy": "Never", "containers": [{"name": "worker", "image": "worker:v1"}]}}}
            }}
        });
        let name = triggered_job_name("nightly");
        assert!(name.starts_with("nightly-") && name.len() <= 63);
        let manifest = cronjob_job_manifest(&cronjob, &name, Some("training")).unwrap();
        assert_eq!(manifest["kind"], "Job");
        assert_eq!(manifest["metadata"]["name"], name);
        assert_eq!(manifest["metadata"]["namespace"], "training");
        assert_eq!(manifest["metadata"]["labels"]["app"], "nightly");
        assert_eq!(
            manifest["metadata"]["ownerReferences"][0]["uid"],
            "cron-uid"
        );
        assert_eq!(
            manifest["spec"]["template"]["spec"]["containers"][0]["image"],
            "worker:v1"
        );
    }
}
