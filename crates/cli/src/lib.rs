use std::{
    collections::BTreeMap,
    env,
    error::Error,
    fs,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

type CliResult<T> = Result<T, Box<dyn Error>>;

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Login,
    Logout,
    Submit {
        cluster: String,
        file: PathBuf,
        request_id: Option<Uuid>,
    },
    Status {
        cluster: String,
        task: Uuid,
    },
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
    if command == "login" {
        return Ok(Command::Login);
    }
    if command == "logout" {
        return Ok(Command::Logout);
    }
    let options = args[1..].chunks(2).collect::<Vec<_>>();
    if options
        .iter()
        .any(|pair| pair.len() != 2 || !pair[0].starts_with("--"))
    {
        return Err("每个参数都需要 --名称 值。".into());
    }
    let mut values = BTreeMap::new();
    for pair in options {
        if values.insert(pair[0].as_str(), pair[1].as_str()).is_some() {
            return Err(format!("参数重复：{}", pair[0]));
        }
    }
    let required = |name: &str| {
        values
            .get(name)
            .map(|value| (*value).to_owned())
            .ok_or_else(|| format!("缺少必需参数 {name}。"))
    };
    match command {
        "submit" => {
            if values
                .keys()
                .any(|name| !matches!(*name, "--cluster" | "--file" | "--request-id"))
            {
                return Err("submit 支持 --cluster、--file 和 --request-id。".into());
            }
            let request_id = values
                .get("--request-id")
                .map(|value| Uuid::parse_str(value).map_err(|_| "--request-id 必须是 UUID。"))
                .transpose()?;
            Ok(Command::Submit {
                cluster: required("--cluster")?,
                file: PathBuf::from(required("--file")?),
                request_id,
            })
        }
        "status" => {
            if values
                .keys()
                .any(|name| !matches!(*name, "--cluster" | "--task"))
            {
                return Err("status 支持 --cluster 和 --task。".into());
            }
            let task = Uuid::parse_str(&required("--task")?).map_err(|_| "--task 必须是 UUID。")?;
            Ok(Command::Status {
                cluster: required("--cluster")?,
                task,
            })
        }
        _ => Err("未知命令。运行 `mini-ai help` 查看用法。".into()),
    }
}

pub async fn run(args: impl IntoIterator<Item = String>) -> CliResult<()> {
    match parse_args(args).map_err(cli_error)? {
        Command::Help => {
            print_help();
            Ok(())
        }
        Command::Login => auth::login().await,
        Command::Logout => auth::logout(),
        Command::Submit {
            cluster,
            file,
            request_id,
        } => {
            let manifest = fs::read_to_string(&file)?;
            let request_id = request_id.unwrap_or_else(Uuid::new_v4);
            println!("request_id: {request_id}");
            std::io::Write::flush(&mut std::io::stdout())?;
            let client = api_client().await?;
            let task = client.submit_yaml(&cluster, &manifest, request_id).await?;
            print_task(&task);
            Ok(())
        }
        Command::Status { cluster, task } => {
            let client = api_client().await?;
            let task = client.task_status(&cluster, task).await?;
            print_task(&task);
            Ok(())
        }
    }
}

fn print_help() {
    println!(
        "mini-ai commands:\n  mini-ai login\n  mini-ai logout\n  mini-ai submit --cluster ID --file workload.yaml [--request-id UUID]\n  mini-ai status --cluster ID --task UUID\n\nEnvironment: MINI_AI_API_URL, OIDC_ISSUER_URL, OIDC_CLI_CLIENT_ID, MINI_AI_ACCESS_TOKEN (optional)"
    );
}

fn cli_error(message: String) -> Box<dyn Error> {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message).into()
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

#[derive(Debug, Clone, Deserialize)]
pub struct Task {
    pub id: String,
    pub name: String,
    pub gpu_count: u32,
    pub status: String,
    pub current_node: Option<String>,
    pub kind: Option<String>,
}

fn print_task(task: &Task) {
    println!("id: {}", task.id);
    println!("name: {}", task.name);
    if let Some(kind) = &task.kind {
        println!("kind: {kind}");
    }
    println!("status: {}", task.status);
    println!("gpu_count: {}", task.gpu_count);
    println!(
        "node: {}",
        task.current_node
            .as_deref()
            .unwrap_or("(queued / unassigned)")
    );
}

#[derive(Deserialize)]
struct TaskResponse {
    task: Task,
}

#[derive(Deserialize)]
struct OverviewResponse {
    tasks: Vec<Task>,
}

#[derive(Serialize)]
struct Submission<'a> {
    manifest_yaml: &'a str,
    request_id: String,
}

struct ApiClient {
    base: String,
    token: String,
    http: Client,
}

impl ApiClient {
    async fn submit_yaml(&self, cluster: &str, yaml: &str, request_id: Uuid) -> CliResult<Task> {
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
                manifest_yaml: yaml,
                request_id: request_id.to_string(),
            })
            .send()
            .await?;
        let response = checked_json::<TaskResponse>(response).await?;
        Ok(response.task)
    }

    async fn task_status(&self, cluster: &str, id: Uuid) -> CliResult<Task> {
        let url = format!(
            "{}/api/v1/clusters/{}/overview",
            self.base,
            encode_path(cluster)
        );
        let response = self.http.get(url).bearer_auth(&self.token).send().await?;
        let overview = checked_json::<OverviewResponse>(response).await?;
        overview
            .tasks
            .into_iter()
            .find(|task| task.id == id.to_string())
            .ok_or_else(|| format!("任务 {id} 不存在，或不属于当前用户。").into())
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
    use std::path::Path;

    use super::{Command, parse_args};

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
            } if cluster == "kind-console" && file == Path::new("deployment.yaml")
        ));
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
}
