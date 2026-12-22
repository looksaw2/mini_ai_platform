use std::{env, sync::Arc, time::Duration};

use futures_util::StreamExt;
use k8s_openapi::api::{apps::v1::Deployment, batch::v1::Job};
use kube::{
    Api, Client,
    runtime::{Controller, controller::Action, watcher},
};

use platform_controller::{GpuWorkload, kube_api::KubernetesApi, reconcile::reconcile_workload};

struct Context {
    client: Client,
    namespace: String,
    resync: Duration,
    retry: Duration,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let namespace = env::var("POD_NAMESPACE")
        .or_else(|_| env::var("CONTROLLER_NAMESPACE"))
        .map_err(|_| "POD_NAMESPACE or CONTROLLER_NAMESPACE must be set")?;
    let resync = positive_seconds("CONTROLLER_RESYNC_SECONDS", 300)?;
    let retry = positive_seconds("CONTROLLER_RETRY_SECONDS", 5)?;
    let client = Client::try_default().await?;
    let context = Arc::new(Context {
        client: client.clone(),
        namespace: namespace.clone(),
        resync: Duration::from_secs(resync),
        retry: Duration::from_secs(retry),
    });
    let workloads: Api<GpuWorkload> = Api::namespaced(client.clone(), &namespace);
    let jobs: Api<Job> = Api::namespaced(client.clone(), &namespace);
    let deployments: Api<Deployment> = Api::namespaced(client, &namespace);
    Controller::new(workloads, watcher::Config::default())
        .owns(jobs, watcher::Config::default())
        .owns(deployments, watcher::Config::default())
        .run(reconcile, error_policy, context)
        .for_each(|result| async move {
            if let Err(error) = result {
                eprintln!("controller watch/reconcile stream error: {error}");
            }
        })
        .await;
    Ok(())
}

async fn reconcile(
    workload: Arc<GpuWorkload>,
    context: Arc<Context>,
) -> Result<Action, platform_controller::ReconcileError> {
    let api = KubernetesApi::new(context.client.clone(), context.namespace.clone());
    reconcile_workload(&api, &workload).await?;
    Ok(Action::requeue(context.resync))
}

fn error_policy(
    _: Arc<GpuWorkload>,
    error: &platform_controller::ReconcileError,
    context: Arc<Context>,
) -> Action {
    eprintln!("GpuWorkload reconcile failed: {error}");
    Action::requeue(context.retry)
}

fn positive_seconds(name: &str, default: u64) -> Result<u64, String> {
    match env::var(name) {
        Ok(value) => value
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0)
            .ok_or_else(|| format!("{name} must be a positive number")),
        Err(env::VarError::NotPresent) => Ok(default),
        Err(_) => Err(format!("{name} could not be read")),
    }
}
