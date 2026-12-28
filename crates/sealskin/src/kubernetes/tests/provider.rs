// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `test_kubernetes_provider.py`'s cases against the port of its `FakeApi`.

use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use serde_json::{Value, json};

use super::fake::Fake;
use super::{Answer, Call, Stand, launch_on, server_with, set, spec};
use crate::kubernetes::{gpus, images, pods, sessions};
use crate::provider::LaunchError;
use crate::server::App;

const IMAGE: &str = "lscr.io/linuxserver/firefox:latest";
const PINNED: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// A server whose namespace is `fake`'s, its own pod read.
async fn started(fake: &Fake, dir: &Path, own: &[(&str, &str)]) -> (Stand, Arc<App>) {
    let stand = Stand::start(fake.handler()).await;
    let app = server_with(dir, stand.kube(dir), own);
    let kube = app.kube.get().expect("a client");
    sessions::inspect_self_as(&app, kube, "sealskin-0")
        .await
        .expect("its pod");
    (stand, app)
}

fn kube(app: &App) -> &crate::kubernetes::Kube {
    app.kube.get().expect("a client")
}

/// The pod `_pod_manifest` builds for the tests' application with `overrides`.
fn manifest(
    app: &App,
    session_id: &str,
    overrides: Value,
    volumes: Value,
    gpu: Option<&Value>,
    template: Option<&Value>,
    vpn: Option<&Value>,
) -> Result<Value, crate::kubernetes::KubeError> {
    let config = json!({ "image": IMAGE, "port": 3000, "docker_overrides": overrides });
    let image = images::session_image(app, IMAGE);
    let seen = kube(app).seen();
    let env = json!({ "SUBFOLDER": "/s/", "PASSWORD": "p" });
    pods::pod_manifest(&pods::Plan {
        session_id,
        config: &config,
        image: &image,
        env: env.as_object().expect("a map"),
        volumes: volumes.as_object().expect("a map"),
        gpu,
        template,
        vpn,
        seen: &seen,
        instance_name: "sealskin",
        vpn_image: &app.settings.vpn_image,
    })
}

fn pin(app: &App, digest: &str) {
    app.running
        .images
        .lock()
        .expect("not poisoned")
        .entry(IMAGE.to_owned())
        .or_default()
        .insert("pinned".into(), json!(digest));
}

fn devices(app: &App) -> Vec<String> {
    app.gpus
        .read()
        .expect("not poisoned")
        .iter()
        .map(|gpu| gpu.device.clone())
        .collect()
}

fn offered(app: &App) -> Vec<Value> {
    app.gpus
        .read()
        .expect("not poisoned")
        .iter()
        .filter_map(|gpu| gpu.offered.clone().map(Value::Object))
        .collect()
}

const S: &str = "ssssssssssssssssssssssssssssssssssss";

#[tokio::test]
async fn the_web_client_is_exported_through_a_pod_log() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    fake.with(|state| {
        state.pod_status = json!({"phase": "Succeeded"});
        state.log = base64::engine::general_purpose::STANDARD.encode("tar bytes");
    });
    pin(&app, PINNED);
    let data = images::export_web_client(&app, kube(&app), IMAGE, "/usr/share/selkies")
        .await
        .expect("an archive");
    assert_eq!(data, b"tar bytes");
    fake.with(|state| {
        let pod = state.posted.last().expect("a pod");
        let container = &pod["spec"]["containers"][0];
        assert_eq!(pod["metadata"]["generateName"], "sealskin-web-");
        assert_eq!(
            pod["metadata"]["labels"]["app.kubernetes.io/component"],
            "web-export"
        );
        assert_eq!(
            container["image"],
            format!("lscr.io/linuxserver/firefox@{PINNED}")
        );
        assert_eq!(
            container["command"][2],
            "tar -cz -C /usr/share/selkies . | base64 | tr -d '\\n'"
        );
        assert_eq!(pod["spec"]["restartPolicy"], "Never");
        assert_eq!(pod["spec"]["automountServiceAccountToken"], false);
        assert_eq!(
            state.deleted,
            [pod["metadata"]["name"].as_str().unwrap_or_default()]
        );
    });
}

#[tokio::test]
async fn a_failed_export_pod_reports_its_log() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    fake.with(|state| {
        state.pod_status = json!({"phase": "Failed"});
        state.log = "tar: /nope: No such file".into();
    });
    let error = images::export_web_client(&app, kube(&app), IMAGE, "/nope")
        .await
        .expect_err("a failure");
    assert!(error.contains("No such file"), "{error}");
    assert_eq!(fake.with(|state| state.deleted.len()), 1);
}

#[tokio::test]
async fn inspect_self_maps_volumes_owner_and_claims() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    let seen = kube(&app).seen();
    assert_eq!(
        Value::Object(seen.labels.clone()),
        json!({"app.kubernetes.io/name": "sealskin", "pod-template-hash": "5d4f"})
    );
    assert_eq!(
        seen.owner,
        Some(
            json!({"apiVersion": "apps/v1", "kind": "Deployment", "name": "sealskin", "uid": "dep-uid", "blockOwnerDeletion": false})
        )
    );
    assert_eq!(crate::kubernetes::instance_name(&app), "sealskin");
    assert_eq!(seen.shared_claims.iter().collect::<Vec<_>>(), ["storage"]);
    let (volume, sub_path) = pods::volume_for(&seen, "/storage/alice/work").expect("a volume");
    assert_eq!(volume["persistentVolumeClaim"]["claimName"], "storage");
    assert_eq!(sub_path, "data/alice/work");
    assert!(
        pods::volume_for(&seen, "/var/run/secrets/kubernetes.io/serviceaccount/token").is_none()
    );
    assert!(pods::volume_for(&seen, "/elsewhere").is_none());
}

#[tokio::test]
async fn pod_manifest_maps_storage_options_and_ownership() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    let pod = manifest(
        &app,
        "11111111-2222-3333-4444-555555555555",
        json!({
            "shm_size": "2g", "mem_limit": "4g", "nano_cpus": 1_500_000_000_i64, "cpu_shares": 512,
            "security_opt": ["seccomp=unconfined", "apparmor:unconfined", "no-new-privileges"],
            "cap_add": ["CAP_SYS_NICE"], "extra_hosts": {"a.test": "10.0.0.1", "b.test": "10.0.0.1"},
            "sysctls": {"net.ipv4.ping_group_range": "0 2147483647"}, "group_add": ["44", "video"],
            "volumes": ["/srv/models:/models:ro"], "tmpfs": {"/scratch": "size=64m"}, "ulimits": ["ignored"],
        }),
        json!({
            "/storage/alice/work": {"bind": "/config", "mode": "rw"},
            "/storage/alice/_sealskin_shared_files": {"bind": "/config/Desktop/files", "mode": "rw"},
        }),
        None,
        None,
        None,
    )
    .expect("a pod");
    let (spec, container) = (&pod["spec"], &pod["spec"]["containers"][0]);
    assert_eq!(pod["metadata"]["generateName"], "sealskin-11111111-");
    assert_eq!(
        pod["metadata"]["labels"]["sealskin.app/session"],
        "11111111-2222-3333-4444-555555555555"
    );
    assert_eq!(
        pod["metadata"]["labels"]["app.kubernetes.io/instance"],
        "sealskin"
    );
    assert_eq!(pod["metadata"]["ownerReferences"][0]["kind"], "Deployment");
    assert_eq!(
        (
            spec["automountServiceAccountToken"].clone(),
            spec["enableServiceLinks"].clone()
        ),
        (json!(false), json!(false))
    );
    assert!(spec.get("affinity").is_none());
    let volume = |name: &Value| {
        spec["volumes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|volume| volume["name"] == *name)
            .cloned()
            .unwrap_or_default()
    };
    let mount = |path: &str| {
        container["volumeMounts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|mount| mount["mountPath"] == path)
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(mount("/config")["subPath"], "data/alice/work");
    assert_eq!(
        mount("/config/Desktop/files")["subPath"],
        "data/alice/_sealskin_shared_files"
    );
    assert_eq!(
        mount("/config/Desktop/files")["name"],
        mount("/config")["name"]
    );
    let claims: Vec<&Value> = spec["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|volume| volume.get("persistentVolumeClaim").is_some())
        .collect();
    assert_eq!(
        claims,
        [
            &json!({"name": mount("/config")["name"], "persistentVolumeClaim": {"claimName": "storage"}})
        ]
    );
    assert_eq!(
        volume(&mount("/dev/shm")["name"])["emptyDir"],
        json!({"medium": "Memory", "sizeLimit": "2Gi"})
    );
    assert_eq!(
        volume(&mount("/scratch")["name"])["emptyDir"],
        json!({"medium": "Memory", "sizeLimit": "64Mi"})
    );
    assert_eq!(mount("/models")["readOnly"], true);
    assert_eq!(
        volume(&mount("/models")["name"])["hostPath"],
        json!({"path": "/srv/models"})
    );
    assert_eq!(
        container["resources"],
        json!({"limits": {"memory": "4Gi", "cpu": "1500m"}, "requests": {"cpu": "500m"}})
    );
    assert_eq!(
        container["securityContext"],
        json!({
            "seccompProfile": {"type": "Unconfined"},
            "appArmorProfile": {"type": "Unconfined"},
            "allowPrivilegeEscalation": false,
            "capabilities": {"add": ["SYS_NICE"]},
        })
    );
    assert_eq!(
        pod["metadata"]["annotations"],
        json!({"container.apparmor.security.beta.kubernetes.io/app": "unconfined"})
    );
    assert_eq!(
        spec["hostAliases"],
        json!([{"ip": "10.0.0.1", "hostnames": ["a.test", "b.test"]}])
    );
    assert_eq!(
        spec["securityContext"],
        json!({"supplementalGroups": [44], "sysctls": [{"name": "net.ipv4.ping_group_range", "value": "0 2147483647"}]})
    );
    assert!(
        container["env"]
            .as_array()
            .expect("a list")
            .contains(&json!({"name": "SUBFOLDER", "value": "/s/"}))
    );
    assert_eq!(
        container["ports"],
        json!([{"name": "http", "containerPort": 3000}])
    );
}

#[tokio::test]
async fn node_bound_storage_pins_sessions_to_the_server_node() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    fake.with(|state| {
        state
            .pvc_modes
            .insert("storage".into(), json!(["ReadWriteOnce"]));
    });
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    let pod = manifest(
        &app,
        S,
        json!({}),
        json!({"/storage/bob": {"bind": "/config"}}),
        None,
        None,
        None,
    )
    .expect("a pod");
    assert_eq!(
        pod["spec"]["affinity"]["podAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"],
        json!([{
            "labelSelector": {"matchLabels": {"app.kubernetes.io/name": "sealskin", "pod-template-hash": "5d4f"}},
            "topologyKey": "kubernetes.io/hostname",
        }])
    );
    let refused = manifest(
        &app,
        S,
        json!({}),
        json!({"/tmp/x": {"bind": "/config"}}),
        None,
        None,
        None,
    );
    assert_eq!(refused.expect_err("a refusal").status, Some(500));
}

#[tokio::test]
async fn gpu_session_requests_the_resource() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    let gpu = json!({
        "device": "nvidia.com/gpu/NVIDIA-L4", "type": "nvidia", "resource": "nvidia.com/gpu",
        "node_selector": {"nvidia.com/gpu.product": "NVIDIA-L4"},
    });
    let pod = manifest(&app, S, json!({}), json!({}), Some(&gpu), None, None).expect("a pod");
    let (spec, container) = (&pod["spec"], &pod["spec"]["containers"][0]);
    assert_eq!(
        container["resources"]["limits"],
        json!({"nvidia.com/gpu": "1"})
    );
    assert_eq!(
        spec["tolerations"],
        json!([{"key": "nvidia.com/gpu", "operator": "Exists"}])
    );
    let mut mig = gpu;
    mig["resource"] = json!("nvidia.com/mig-1g.10gb");
    mig["node_selector"] = json!({});
    let mig = manifest(&app, S, json!({}), json!({}), Some(&mig), None, None).expect("a pod");
    assert_eq!(
        mig["spec"]["tolerations"],
        json!([{"key": "nvidia.com/mig-1g.10gb", "operator": "Exists"}, {"key": "nvidia.com/gpu", "operator": "Exists"}])
    );
    assert_eq!(
        spec["nodeSelector"],
        json!({"kubernetes.io/os": "linux", "nvidia.com/gpu.product": "NVIDIA-L4"})
    );
    assert_eq!(spec["runtimeClassName"], "nvidia");
    assert!(
        container["env"]
            .as_array()
            .expect("a list")
            .contains(&json!({"name": "NVIDIA_DRIVER_CAPABILITIES", "value": "all"}))
    );
}

#[tokio::test]
async fn launch_waits_for_the_pod_and_falls_back_without_runtime_class() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    fake.with(|state| state.reject_runtime_class = true);
    let gpu = json!({"device": "nvidia.com/gpu", "type": "nvidia", "resource": "nvidia.com/gpu", "node_selector": {}});
    let launched = launch_on(
        &app,
        S,
        &spec(json!({}), json!({"SUBFOLDER": "/s/"}), json!({}), Some(gpu)),
        None,
    )
    .await
    .expect("a session");
    assert_eq!(
        (
            launched.instance_id.as_str(),
            launched.ip.as_str(),
            launched.port
        ),
        ("sealskin-ssssssss-x1y2z", "fd00::5", json!(3000))
    );
    assert!(fake.with(|state| state.posted[0]["spec"].get("runtimeClassName").is_none()));
}

#[tokio::test]
async fn launch_failures_delete_the_pod() {
    for (status, detail) in [
        (
            json!({"phase": "Failed", "containerStatuses": [{"state": {"terminated": {"reason": "OOMKilled"}}}]}),
            "OOMKilled",
        ),
        (
            json!({"phase": "Pending", "containerStatuses": [{"state": {"waiting": {"reason": "InvalidImageName"}}}]}),
            "InvalidImageName",
        ),
        (
            json!({"phase": "Pending", "containerStatuses": [{"state": {"waiting": {"reason": "ImagePullBackOff", "message": "manifest unknown"}}}]}),
            "manifest unknown",
        ),
    ] {
        let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
        let stand = Stand::start(fake.handler()).await;
        let mut client = stand.kube(dir.path());
        client.waits.pull_failure = -1.0;
        let app = server_with(dir.path(), client, &[]);
        sessions::inspect_self_as(&app, kube(&app), "sealskin-0")
            .await
            .expect("its pod");
        fake.with(|state| state.pod_status = status);
        match launch_on(&app, S, &spec(json!({}), json!({}), json!({}), None), None).await {
            Err(LaunchError::Refused(_, said)) => assert!(said.contains(detail), "{said}"),
            other => panic!("a refusal, not {other:?}"),
        }
        assert_eq!(
            fake.with(|state| state.deleted.clone()),
            ["sealskin-ssssssss-x1y2z"]
        );
    }
}

#[tokio::test]
async fn running_state_and_managed_instances() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    fake.with(|state| {
        state.pods.insert("done".into(), json!({"metadata": {"name": "done"}, "status": {"phase": "Succeeded"}}));
        state.pods.insert(
            "leaving".into(),
            json!({"metadata": {"name": "leaving", "deletionTimestamp": "2026-01-01T00:00:00Z"}, "status": {"phase": "Running"}}),
        );
        state.pods.insert(
            "mine".into(),
            json!({"metadata": {
                "name": "mine", "creationTimestamp": "2026-09-26T00:00:00Z",
                "labels": {"app.kubernetes.io/managed-by": "sealskin", "app.kubernetes.io/instance": "sealskin"},
            }, "status": {"phase": "Running"}}),
        );
    });
    let kube = kube(&app);
    assert!(sessions::is_running(kube, "mine").await.expect("an answer"));
    for gone in ["done", "leaving", "missing"] {
        assert!(
            !sessions::is_running(kube, gone).await.expect("an answer"),
            "{gone}"
        );
    }
    let owned = sessions::managed_instances(kube, "sealskin")
        .await
        .expect("an answer");
    assert_eq!(owned.len(), 1);
    assert_eq!(
        owned.get("mine").copied(),
        crate::provider::epoch("2026-09-26T00:00:00Z")
    );
    sessions::stop(kube, "mine").await;
    sessions::stop(kube, "missing").await;
    assert_eq!(
        fake.with(|state| state.deleted.clone()),
        ["mine", "missing"]
    );
}

fn node(labels: Value, allocatable: Value) -> Value {
    json!({"metadata": {"labels": labels}, "status": {"allocatable": allocatable}})
}

#[tokio::test]
async fn detect_gpus_from_nodes_and_quota() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    fake.with(|state| {
        state.nodes = vec![
            node(json!({"nvidia.com/gpu.product": "NVIDIA-L4"}), json!({"nvidia.com/gpu": "4", "cpu": "32"})),
            node(json!({}), json!({"gpu.intel.com/i915": "1", "gpu.intel.com/millicores": "1000"})),
            node(json!({"nvidia.com/gpu.workload.config": "vm-passthrough"}), json!({"nvidia.com/pgpu": "1"})),
            json!({"metadata": {"labels": {}}, "spec": {"unschedulable": true}, "status": {"allocatable": {"amd.com/gpu": "1"}}}),
            node(json!({}), json!({"nvidia.com/h100": "8"})),
            // GPUs and their audio functions bound for virtual machines, on a node without the operator's label
            node(
                json!({"nvidia.com/gpu.product": "NVIDIA-A10"}),
                json!({
                    "nvidia.com/GA102GL_A10": "2", "nvidia.com/AD102_HIGH_DEFINITION_AUDIO_CONTROLLER": "1",
                    "nvidia.com/NVIDIA_A10-12Q": "4", "nvidia.com/mig-1g.10gb.me": "7",
                }),
            ),
            node(json!({"amd.com/gpu.product-name": "AMD_Radeon_PRO_W7900"}), json!({"amd.com/gpu": "2", "amd.com/cpx_nps1": "8"})),
            node(json!({"gpu.intel.com/product": "Arc_B580"}), json!({"gpu.intel.com/xe": "1", "gpu.intel.com/monitoring": "1"})),
        ];
        state.quotas = vec![json!({"spec": {"hard": {"requests.nvidia.com/h100": "0"}}})];
    });
    gpus::detect(&app, kube(&app)).await.expect("the GPUs");
    let found: Vec<(Value, Value, Value)> = offered(&app)
        .iter()
        .map(|gpu| {
            (
                gpu["device"].clone(),
                gpu["type"].clone(),
                gpu["driver"].clone(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            (
                json!("amd.com/gpu/AMD_Radeon_PRO_W7900"),
                json!("dri3"),
                json!("amdgpu")
            ),
            (json!("gpu.intel.com/i915"), json!("dri3"), json!("i915")),
            (
                json!("gpu.intel.com/xe/Arc_B580"),
                json!("dri3"),
                json!("xe")
            ),
            (
                json!("nvidia.com/gpu/NVIDIA-L4"),
                json!("nvidia"),
                json!("nvidia")
            ),
            (
                json!("nvidia.com/mig-1g.10gb.me/NVIDIA-A10"),
                json!("nvidia"),
                json!("nvidia")
            ),
        ]
    );
    assert_eq!(
        offered(&app)[0]["node_selector"],
        json!({"amd.com/gpu.product-name": "AMD_Radeon_PRO_W7900"})
    );
    assert_eq!(
        offered(&app)[2]["node_selector"],
        json!({"gpu.intel.com/product": "Arc_B580"})
    );
    // A DRA device class that pods request as an extended resource.
    fake.with(|state| {
        state.nodes.clear();
        state.device_classes = Some(vec![
            json!({"metadata": {"name": "gpu.nvidia.com"}, "spec": {"extendedResourceName": "nvidia.com/gpu"}}),
            json!({"metadata": {"name": "gpu.intel.com"}, "spec": {}}),
        ]);
    });
    gpus::detect(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(devices(&app), ["nvidia.com/gpu"]);
}

#[tokio::test]
async fn detect_gpus_falls_back_to_this_node() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    fake.with(|state| state.nodes_forbidden = true);
    let render = |nodes: &[(&str, &str)]| -> Vec<crate::server::Gpu> {
        nodes
            .iter()
            .map(|(device, driver)| crate::server::Gpu {
                device: (*device).into(),
                driver: (*driver).into(),
                model: None,
                index: None,
                offered: None,
            })
            .collect()
    };
    let scan = |render: Vec<crate::server::Gpu>, nvidia: std::path::PathBuf| {
        let app = Arc::clone(&app);
        async move {
            *app.kube.get().expect("a client").scanned.lock().await = None;
            gpus::refresh_with(&app, app.kube.get().expect("a client"), move || {
                gpus::resources_of(&render, &nvidia)
            })
            .await
            .expect("the GPUs");
        }
    };
    let no_nvidia = dir.path().join("no-nvidia");
    // A render node of NVIDIA's driver; another driver's has no resource.
    scan(
        render(&[
            ("/dev/dri/renderD128", "nvidia"),
            ("/dev/dri/renderD129", "simpledrm"),
        ]),
        no_nvidia.clone(),
    )
    .await;
    assert_eq!(devices(&app), ["nvidia.com/gpu"]);
    scan(Vec::new(), no_nvidia).await;
    assert!(devices(&app).is_empty());
    // A GPU NVIDIA's driver lists, with no render node, under quotas that leave nvidia.com/gpu open.
    let nvidia = dir.path().join("gpus");
    std::fs::create_dir_all(nvidia.join("0000:06:00.0")).expect("a GPU");
    fake.with(|state| {
        state.quotas = vec![json!({"spec": {"hard": {"requests.nvidia.com/h100": "0", "limits.nvidia.com/h100": "0"}}})];
    });
    scan(Vec::new(), nvidia).await;
    assert_eq!(devices(&app), ["nvidia.com/gpu"]);
}

#[tokio::test]
async fn detect_gpus_from_the_quota_without_nodes() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    fake.with(|state| {
        state.nodes_forbidden = true;
        state.quotas = vec![
            json!({"status": {"hard": {"requests.nvidia.com/gpu": "4", "requests.nvidia.com/h100": "0", "pods": "50"}}}),
            json!({"spec": {"hard": {"amd.com/gpu": "2"}}}),
        ];
    });
    let kube = kube(&app);
    *kube.scanned.lock().await = None;
    gpus::refresh_with(&app, kube, || vec!["gpu.intel.com/i915".to_owned()])
        .await
        .expect("the GPUs");
    assert_eq!(devices(&app), ["amd.com/gpu", "nvidia.com/gpu"]);
}

#[tokio::test]
async fn quota_scopes_decide_which_zero_caps_apply() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    let preemptible = json!({"matchExpressions": [{"scopeName": "PriorityClass", "operator": "NotIn", "values": ["preemptible"]}]});
    fake.with(|state| {
        state.nodes = vec![node(json!({}), json!({"nvidia.com/h100": "8", "nvidia.com/gpu": "2"}))];
        state.quotas = vec![
            json!({"spec": {"hard": {"requests.nvidia.com/h100": "0"}, "scopeSelector": preemptible}}),
            json!({"spec": {"hard": {"requests.nvidia.com/gpu": "0"}, "scopes": ["BestEffort"]}}),
        ];
    });
    gpus::detect(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(devices(&app), ["nvidia.com/gpu"]);
    fake.with(|state| {
        state.pod_templates.insert(
            "sealskin-session".into(),
            json!({"template": {"spec": {"priorityClassName": "preemptible", "containers": []}}}),
        );
    });
    gpus::detect(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(devices(&app), ["nvidia.com/gpu", "nvidia.com/h100"]);
    assert!(pods::quota_applies(
        &json!({"spec": {"scopes": ["NotBestEffort", "NotTerminating"]}}),
        &json!({})
    ));
    assert!(!pods::quota_applies(
        &json!({"spec": {"scopes": ["Terminating"]}}),
        &json!({})
    ));
    assert!(pods::quota_applies(
        &json!({"spec": {"scopes": ["Terminating"]}}),
        &json!({"activeDeadlineSeconds": 60})
    ));
    let exists = json!({"spec": {"scopeSelector": {"matchExpressions": [{"scopeName": "PriorityClass", "operator": "Exists"}]}}});
    assert!(!pods::quota_applies(&exists, &json!({})));
    assert!(pods::quota_applies(
        &exists,
        &json!({"priorityClassName": "a"})
    ));
}

#[tokio::test]
async fn gpu_options_from_pod_templates() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    fake.with(|state| {
        state.nodes = vec![node(json!({}), json!({"nvidia.com/gpu": "4"}))];
        state.pod_templates.insert(
            "sealskin-session".into(),
            json!({"template": {"spec": {"runtimeClassName": "kata-qemu", "containers": [{"name": "app", "image": "x"}]}}}),
        );
        state.pod_templates.insert(
            "radeon".into(),
            json!({
                "metadata": {"labels": {"sealskin.app/gpu": "amdgpu"}},
                "template": {"spec": {
                    "nodeSelector": {"amd.com/gpu.product-name": "AMD_Radeon_PRO_W7900"},
                    "containers": [{"name": "app", "image": "x", "resources": {"limits": {"amd.com/gpu": "1"}}}],
                }},
            }),
        );
        state.pod_templates.insert(
            "l40-dra".into(),
            json!({
                "metadata": {"labels": {"sealskin.app/gpu": "nvidia"}},
                "template": {"spec": {
                    "resourceClaims": [{"name": "gpu", "resourceClaimTemplateName": "l40"}],
                    "containers": [{"name": "app", "image": "x", "resources": {"claims": [{"name": "gpu"}]}}],
                }},
            }),
        );
    });
    gpus::detect(&app, kube(&app)).await.expect("the GPUs");
    let found: Vec<(Value, Value, Value)> = offered(&app)
        .iter()
        .map(|gpu| {
            (
                gpu["device"].clone(),
                gpu["driver"].clone(),
                gpu["type"].clone(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            (json!("l40-dra"), json!("nvidia"), json!("nvidia")),
            (json!("radeon"), json!("amdgpu"), json!("dri3"))
        ]
    );
    let options = offered(&app);
    let no_spec = |gpu: &Value| spec(json!({}), json!({}), json!({}), Some(gpu.clone()));
    let tttt = "tttttttttttttttttttttttttttttttttttt";
    launch_on(&app, S, &no_spec(&options[0]), None)
        .await
        .expect("a session");
    launch_on(&app, tttt, &no_spec(&options[1]), None)
        .await
        .expect("a session");
    fake.with(|state| {
        let (dra, radeon) = (&state.posted[0], &state.posted[1]);
        let app_container = &dra["spec"]["containers"][0];
        assert_eq!(
            dra["spec"]["resourceClaims"],
            json!([{"name": "gpu", "resourceClaimTemplateName": "l40"}])
        );
        assert_eq!(
            app_container["resources"],
            json!({"claims": [{"name": "gpu"}]})
        );
        assert_eq!(app_container["image"], IMAGE);
        // The session template's runtime class stands; the NVIDIA capabilities still apply.
        assert_eq!(dra["spec"]["runtimeClassName"], "kata-qemu");
        assert!(
            app_container["env"]
                .as_array()
                .expect("a list")
                .contains(&json!({"name": "NVIDIA_DRIVER_CAPABILITIES", "value": "all"}))
        );
        assert_eq!(
            radeon["spec"]["nodeSelector"]["amd.com/gpu.product-name"],
            "AMD_Radeon_PRO_W7900"
        );
        assert_eq!(
            radeon["spec"]["containers"][0]["resources"],
            json!({"limits": {"amd.com/gpu": "1"}})
        );
        assert!(radeon["spec"].get("tolerations").is_none());
        assert_eq!(
            radeon["spec"]["containers"].as_array().map(Vec::len),
            Some(1)
        );
        state.pod_templates.remove("radeon");
    });
    let uuuu = "uuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuu";
    match launch_on(&app, uuuu, &no_spec(&options[1]), None).await {
        Err(LaunchError::Refused(status, _)) => assert_eq!(status.as_u16(), 400),
        other => panic!("a refusal, not {other:?}"),
    }
}

#[tokio::test]
async fn gpu_options_follow_pod_templates_while_running() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    let template = |driver: &str| json!({"metadata": {"labels": {"sealskin.app/gpu": driver}}, "template": {"spec": {}}});
    fake.with(|state| {
        state
            .pod_templates
            .insert("radeon".into(), template("amdgpu"));
    });
    gpus::detect(&app, kube(&app)).await.expect("the GPUs");
    let pairs = |app: &App| -> Vec<(Value, Value, Value)> {
        offered(app)
            .iter()
            .map(|gpu| {
                (
                    gpu["device"].clone(),
                    gpu["driver"].clone(),
                    gpu["type"].clone(),
                )
            })
            .collect()
    };
    assert_eq!(
        pairs(&app),
        [(json!("radeon"), json!("amdgpu"), json!("dri3"))]
    );
    fake.with(|state| {
        state
            .pod_templates
            .insert("radeon".into(), template("nvidia"));
        state.pod_templates.insert("arc".into(), template("xe"));
    });
    gpus::refresh(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(
        pairs(&app),
        [
            (json!("arc"), json!("xe"), json!("dri3")),
            (json!("radeon"), json!("nvidia"), json!("nvidia"))
        ]
    );
    // With the templates gone the cluster is scanned, once.
    fake.with(|state| {
        state.nodes = vec![node(json!({}), json!({"nvidia.com/gpu": "4"}))];
        state.pod_templates.clear();
    });
    gpus::refresh(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(devices(&app), ["nvidia.com/gpu"]);
    fake.with(|state| state.nodes.clear());
    gpus::refresh(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(devices(&app), ["nvidia.com/gpu"]);
}

#[tokio::test]
async fn gpu_options_stand_while_the_templates_cannot_be_read() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    fake.with(|state| {
        state.pod_templates.insert("radeon".into(), json!({"metadata": {"labels": {"sealskin.app/gpu": "amdgpu"}}, "template": {"spec": {}}}));
    });
    gpus::detect(&app, kube(&app)).await.expect("the GPUs");
    fake.with(|state| state.nodes = vec![node(json!({}), json!({"nvidia.com/gpu": "4"}))]);
    fake.with(|state| state.pod_templates_unanswered = true);
    gpus::refresh(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(devices(&app), ["radeon"], "unreachable");
    fake.with(|state| state.pod_templates_unanswered = false);
    for failure in [503, 429, 401] {
        fake.with(|state| state.pod_templates_failure = Some(failure));
        gpus::refresh(&app, kube(&app)).await.expect("the GPUs");
        assert_eq!(devices(&app), ["radeon"], "{failure}");
    }
    fake.with(|state| state.pod_templates_failure = Some(403));
    gpus::refresh(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(devices(&app), ["nvidia.com/gpu"], "a Role withholding them");
}

#[tokio::test]
async fn nvidia_defaults_yield_to_the_template() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    let gpu = json!({"device": "nvidia.com/gpu", "type": "nvidia", "resource": "nvidia.com/gpu", "node_selector": {}});
    let template = json!({"spec": {
        "runtimeClassName": "gvisor",
        "containers": [{"name": "app", "env": [{"name": "NVIDIA_DRIVER_CAPABILITIES", "value": "compute,video"}]}],
    }});
    let pod = manifest(
        &app,
        S,
        json!({}),
        json!({}),
        Some(&gpu),
        Some(&template),
        None,
    )
    .expect("a pod");
    assert_eq!(pod["spec"]["runtimeClassName"], "gvisor");
    let set: Vec<&Value> = pod["spec"]["containers"][0]["env"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["name"] == "NVIDIA_DRIVER_CAPABILITIES")
        .collect();
    assert_eq!(
        set,
        [&json!({"name": "NVIDIA_DRIVER_CAPABILITIES", "value": "compute,video"})]
    );
}

#[tokio::test]
async fn unschedulable_pod_gives_up() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let stand = Stand::start(fake.handler()).await;
    let mut client = stand.kube(dir.path());
    client.waits.unschedulable = -1.0;
    let app = server_with(dir.path(), client, &[]);
    sessions::inspect_self_as(&app, kube(&app), "sealskin-0")
        .await
        .expect("its pod");
    fake.with(|state| {
        state.pod_status = json!({
            "phase": "Pending",
            "conditions": [{"type": "PodScheduled", "status": "False", "message": "0/3 nodes: Insufficient amd.com/gpu"}],
        });
    });
    match launch_on(&app, S, &spec(json!({}), json!({}), json!({}), None), None).await {
        Err(LaunchError::Refused(status, detail)) => {
            assert_eq!(status.as_u16(), 503);
            assert!(detail.contains("Insufficient amd.com/gpu"), "{detail}");
        }
        other => panic!("a refusal, not {other:?}"),
    }
}

#[tokio::test]
async fn pinned_digest_becomes_the_session_image() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    pin(&app, PINNED);
    let template = json!({"spec": {"containers": [{"name": "app", "image": "x", "imagePullPolicy": "Always"}]}});
    let pod = manifest(&app, S, json!({}), json!({}), None, Some(&template), None).expect("a pod");
    assert_eq!(
        pod["spec"]["containers"][0]["image"],
        format!("lscr.io/linuxserver/firefox@{PINNED}")
    );
    assert_eq!(
        pod["spec"]["containers"][0]["imagePullPolicy"],
        "IfNotPresent"
    );
    let info = images::local_image_info(&app, IMAGE).expect("pinned");
    assert_eq!(info["short_id"], "aaaaaaaaaaaa");
    assert_eq!(
        info["digests"],
        json!([format!("lscr.io/linuxserver/firefox@{PINNED}")])
    );
}

fn regcred() -> Value {
    let document = json!({"auths": {"registry.example": {"auth": base64::engine::general_purpose::STANDARD.encode("u:p")}}});
    json!({
        "type": "kubernetes.io/dockerconfigjson",
        "data": {".dockerconfigjson": base64::engine::general_purpose::STANDARD.encode(document.to_string())},
    })
}

#[tokio::test]
async fn the_session_templates_pull_secrets_serve_the_registry() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let config = dir.path().join("config.json");
    let (_stand, app) = started(
        &fake,
        dir.path(),
        &[("registry_auth_path", config.to_str().expect("UTF-8"))],
    )
    .await;
    fake.with(|state| {
        state.pod_templates.insert(
            "sealskin-session".into(),
            json!({"template": {"spec": {"imagePullSecrets": [{"name": "regcred"}, {"name": "gone"}], "containers": [{"name": "app", "image": "x"}]}}}),
        );
        state.secrets.insert("regcred".into(), regcred());
    });
    let auths = images::registry_credentials(&app, kube(&app))
        .await
        .expect("credentials");
    assert_eq!(
        auths.get("registry.example"),
        Some(&("u".to_owned(), "p".to_owned()))
    );
    assert_eq!(auths.len(), 1);
    std::fs::write(
        &config,
        r#"{"auths": {"registry.example": {"username": "file", "password": "wins"}}}"#,
    )
    .expect("the file");
    let auths = images::registry_auths(&app, kube(&app)).await;
    assert_eq!(
        auths.get("registry.example"),
        Some(&("file".to_owned(), "wins".to_owned()))
    );
}

#[tokio::test]
async fn a_mirror_names_the_image_a_session_runs() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(
        &fake,
        dir.path(),
        &[("image_mirrors", "lscr.io=registry.example/lscr")],
    )
    .await;
    let template = json!({"spec": {"containers": [{"name": "app", "image": "x"}]}});
    let pod = manifest(&app, S, json!({}), json!({}), None, Some(&template), None).expect("a pod");
    assert_eq!(
        pod["spec"]["containers"][0]["image"],
        "registry.example/lscr/linuxserver/firefox:latest"
    );
    pin(&app, PINNED);
    let pod = manifest(&app, S, json!({}), json!({}), None, Some(&template), None).expect("a pod");
    assert_eq!(
        pod["spec"]["containers"][0]["image"],
        format!("registry.example/lscr/linuxserver/firefox@{PINNED}")
    );
}

#[test]
fn quantities_and_the_limits_too_low_for_a_desktop() {
    for (text, number) in [
        ("100m", 0.1),
        ("2", 2.0),
        ("0.5", 0.5),
        ("1Gi", 1_073_741_824.0),
        ("1500M", 1.5e9),
        ("1e3", 1000.0),
        ("2E", 2e18),
    ] {
        assert_eq!(pods::quantity(text), Some(number), "{text}");
    }
    assert_eq!(pods::quantity("much"), None);
    let pod = |limits: Value| {
        json!({ "spec": { "containers": [
        { "name": "beside", "resources": { "limits": { "cpu": "10m" } } },
        { "name": "app", "resources": { "limits": limits } },
    ] } })
    };
    let low = |sent: Value, admitted: Value| pods::low_limits(&pod(sent), &pod(admitted));
    let small = json!({ "cpu": "100m", "memory": "1Gi" });
    assert_eq!(low(json!({}), small.clone()), Some(small.clone()));
    // What SealSkin asked for is its administrator's choice, each of the two by itself.
    assert_eq!(low(small.clone(), small.clone()), None);
    assert_eq!(
        low(json!({ "cpu": "100m" }), small),
        Some(json!({ "memory": "1Gi" }))
    );
    assert_eq!(low(json!({}), json!({ "cpu": "1", "memory": "2Gi" })), None);
    assert_eq!(low(json!({}), json!({ "nvidia.com/gpu": "1" })), None);
}

#[test]
fn docker_quantity() {
    assert_eq!(pods::docker_quantity(&json!("2g")), "2Gi");
    assert_eq!(pods::docker_quantity(&json!("512m")), "512Mi");
    assert_eq!(pods::docker_quantity(&json!("1024")), "1024");
    assert_eq!(pods::docker_quantity(&json!("1.5G")), "1.5Gi");
    assert_eq!(pods::docker_quantity(&json!(1024)), "1024");
}

#[tokio::test]
async fn session_pods_start_from_the_namespace_pod_template() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    fake.with(|state| {
        state.pvc_modes.insert("storage".into(), json!(["ReadWriteOnce"]));
        state.pod_templates.insert(
            "sealskin-session".into(),
            json!({"template": {
                "metadata": {"labels": {"team": "a"}, "annotations": {"note": "x"}},
                "spec": {
                    "runtimeClassName": "gvisor",
                    "priorityClassName": "desktops",
                    "nodeSelector": {"pool": "desktops"},
                    "tolerations": [{"key": "desktops", "operator": "Exists"}],
                    "affinity": {"nodeAffinity": {"preferredDuringSchedulingIgnoredDuringExecution": []}},
                    "containers": [
                        {"name": "sidecar", "image": "proxy"},
                        {
                            "name": "app", "image": "placeholder", "imagePullPolicy": "Always",
                            "resources": {"requests": {"cpu": "1"}, "limits": {"memory": "8Gi"}},
                            "env": [{"name": "SITE", "value": "1"}],
                        },
                    ],
                },
            }}),
        );
    });
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    let gpu = json!({"device": "amd.com/gpu", "type": "dri3", "resource": "amd.com/gpu", "node_selector": {}});
    let launched = spec(
        json!({"mem_limit": "2g"}),
        json!({"SUBFOLDER": "/s/"}),
        json!({"/storage/x": {"bind": "/config"}}),
        Some(gpu),
    );
    launch_on(&app, S, &launched, None)
        .await
        .expect("a session");
    fake.with(|state| {
        let pod = &state.posted[0];
        let spec = &pod["spec"];
        let (app_container, sidecar) = (&spec["containers"][0], &spec["containers"][1]);
        assert_eq!((sidecar["name"].clone(), app_container["name"].clone()), (json!("sidecar"), json!("app")));
        assert_eq!(app_container["image"], IMAGE);
        assert_eq!(app_container["imagePullPolicy"], "Always");
        assert_eq!(app_container["resources"], json!({"requests": {"cpu": "1"}, "limits": {"memory": "2Gi", "amd.com/gpu": "1"}}));
        assert_eq!(app_container["env"][0], json!({"name": "SITE", "value": "1"}));
        assert!(app_container["env"].as_array().expect("a list").contains(&json!({"name": "SUBFOLDER", "value": "/s/"})));
        assert_eq!((spec["runtimeClassName"].clone(), spec["priorityClassName"].clone()), (json!("gvisor"), json!("desktops")));
        assert_eq!(spec["nodeSelector"], json!({"pool": "desktops", "kubernetes.io/os": "linux"}));
        assert_eq!(spec["tolerations"], json!([{"key": "desktops", "operator": "Exists"}, {"key": "amd.com/gpu", "operator": "Exists"}]));
        assert!(spec["affinity"].get("nodeAffinity").is_some() && spec["affinity"].get("podAffinity").is_some());
        assert_eq!(spec["automountServiceAccountToken"], false);
        assert_eq!(pod["metadata"]["labels"]["team"], "a");
        assert_eq!(pod["metadata"]["annotations"], json!({"note": "x"}));
    });
}

#[tokio::test]
async fn an_app_template_lays_its_pod_template_between_the_session_and_gpu_templates() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    fake.with(|state| {
        state.pod_templates.insert(
            "sealskin-session".into(),
            json!({"template": {
                "metadata": {"labels": {"team": "a"}},
                "spec": {
                    "nodeSelector": {"pool": "desktops"},
                    "tolerations": [{"key": "desktops", "operator": "Exists"}],
                    "containers": [{"name": "app", "image": "x", "resources": {"requests": {"cpu": "1"}}}],
                },
            }}),
        );
        state.pod_templates.insert(
            "cad-workstation".into(),
            json!({"template": {
                "metadata": {
                    "labels": {"example.com/profile": "cad", "app.kubernetes.io/component": "other", "app.kubernetes.io/managed-by": "x"},
                    "annotations": {"example.com/policy": "workstation"},
                },
                "spec": {
                    "nodeSelector": {"workload-type": "cad", "amd.com/gpu.product-name": "any"},
                    "tolerations": [{"key": "workload-type", "operator": "Equal", "value": "cad", "effect": "NoSchedule"}],
                    "automountServiceAccountToken": true,
                    "restartPolicy": "Always",
                    "containers": [{"name": "app", "image": "placeholder", "resources": {"limits": {"memory": "16Gi"}}}],
                },
            }}),
        );
        state.pod_templates.insert(
            "radeon".into(),
            json!({
                "metadata": {"labels": {"sealskin.app/gpu": "amdgpu"}},
                "template": {"spec": {
                    "nodeSelector": {"amd.com/gpu.product-name": "AMD_Radeon_PRO_W7900"},
                    "containers": [{"name": "app", "image": "x", "resources": {"limits": {"amd.com/gpu": "1"}}}],
                }},
            }),
        );
    });
    gpus::detect(&app, kube(&app)).await.expect("the GPUs");
    let with_template = |name: &str, gpu: Option<Value>| {
        let mut launched = spec(json!({}), json!({}), json!({}), gpu);
        launched.app_config["provider_config"]["pod_template"] = json!(name);
        launched
    };
    let gpu = offered(&app)[0].clone();
    launch_on(&app, S, &with_template("cad-workstation", Some(gpu)), None)
        .await
        .expect("a session");
    fake.with(|state| {
        let pod = &state.posted[0];
        let (spec, labels) = (&pod["spec"], &pod["metadata"]["labels"]);
        assert_eq!((labels["team"].clone(), labels["example.com/profile"].clone()), (json!("a"), json!("cad")));
        assert_eq!(labels["app.kubernetes.io/component"], "session");
        assert_eq!(labels["app.kubernetes.io/managed-by"], "sealskin");
        assert_eq!(pod["metadata"]["annotations"], json!({"example.com/policy": "workstation"}));
        assert_eq!(
            spec["nodeSelector"],
            json!({"pool": "desktops", "workload-type": "cad", "amd.com/gpu.product-name": "AMD_Radeon_PRO_W7900", "kubernetes.io/os": "linux"})
        );
        let keys: Vec<&Value> = spec["tolerations"].as_array().into_iter().flatten().map(|toleration| &toleration["key"]).collect();
        assert_eq!(keys, [&json!("desktops"), &json!("workload-type")]);
        assert_eq!((spec["automountServiceAccountToken"].clone(), spec["restartPolicy"].clone()), (json!(false), json!("Never")));
        assert_eq!(spec["containers"][0]["image"], IMAGE);
        assert_eq!(spec["containers"][0]["resources"], json!({"requests": {"cpu": "1"}, "limits": {"memory": "16Gi", "amd.com/gpu": "1"}}));
    });
    let tttt = "tttttttttttttttttttttttttttttttttttt";
    match launch_on(&app, tttt, &with_template("gone", None), None).await {
        Err(LaunchError::Refused(status, detail)) => {
            assert_eq!(status.as_u16(), 400);
            assert!(detail.contains("'gone'"), "{detail}");
        }
        other => panic!("a refusal, not {other:?}"),
    }
    match launch_on(&app, tttt, &with_template("../secrets/server", None), None).await {
        Err(LaunchError::Refused(status, _)) => assert_eq!(status.as_u16(), 400),
        other => panic!("a refusal, not {other:?}"),
    }
    assert_eq!(fake.with(|state| state.posted.len()), 1);
}

#[tokio::test]
async fn pending_timeout_reports_the_last_warning() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let stand = Stand::start(fake.handler()).await;
    let mut client = stand.kube(dir.path());
    client.waits.pending = 0.0;
    let app = server_with(dir.path(), client, &[]);
    sessions::inspect_self_as(&app, kube(&app), "sealskin-0")
        .await
        .expect("its pod");
    fake.with(|state| {
        state.pod_status = json!({"phase": "Pending", "containerStatuses": [{"state": {"waiting": {"reason": "ContainerCreating"}}}]});
        state.events = vec![
            json!({"lastTimestamp": "2026-09-26T00:00:01Z", "message": "older"}),
            json!({"lastTimestamp": "2026-09-26T00:00:09Z", "message": "MountVolume.MountDevice failed"}),
        ];
    });
    match launch_on(&app, S, &spec(json!({}), json!({}), json!({}), None), None).await {
        Err(LaunchError::Refused(status, detail)) => {
            assert_eq!(status.as_u16(), 504);
            assert!(
                detail.contains("MountVolume.MountDevice failed"),
                "{detail}"
            );
        }
        other => panic!("a refusal, not {other:?}"),
    }
    assert_eq!(
        fake.with(|state| state.deleted.clone()),
        ["sealskin-ssssssss-x1y2z"]
    );
}

const SESSION_OVERLAY: &str = r#"
metadata: {labels: {tier: desktop}}
spec:
  runtimeClassName: gvisor
  tolerations: [{key: sealskin, operator: Exists}]
  imagePullSecrets: [{name: regcred}]
  containers:
  - name: app
    resources:
      requests: {cpu: "1", ephemeral-storage: 4Gi}
      limits: {cpu: 1200m, ephemeral-storage: 4800Mi}
"#;

#[tokio::test]
async fn sealskin_overlays_lie_over_the_pod_templates_of_their_layer() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    fake.with(|state| {
        state.pod_templates.insert(
            "sealskin-session".into(),
            json!({"template": {
                "metadata": {"labels": {"team": "a"}},
                "spec": {
                    "runtimeClassName": "kata",
                    "nodeSelector": {"pool": "desktops"},
                    "containers": [{"name": "app", "image": "x", "resources": {"requests": {"cpu": "2", "memory": "1Gi"}}}],
                },
            }}),
        );
        state.pod_templates.insert(
            "cad-workstation".into(),
            json!({"template": {"spec": {"nodeSelector": {"workload-type": "cad"}, "containers": [{"name": "app", "image": "x"}]}}}),
        );
    });
    set(
        &app,
        &[
            ("kubernetes_session_overlay", SESSION_OVERLAY),
            (
                "kubernetes_gpu_options",
                "- name: l40s\n  driver: nvidia\n  template:\n    spec:\n      nodeSelector: {gpu: l40s}\n      containers: [{name: app, resources: {limits: {nvidia.com/gpu: 1}}}]\n",
            ),
        ],
    );
    gpus::detect(&app, kube(&app)).await.expect("the GPUs");
    let gpu = offered(&app)[0].clone();
    assert_eq!(
        (
            gpu["device"].clone(),
            gpu["driver"].clone(),
            gpu["type"].clone()
        ),
        (json!("l40s"), json!("nvidia"), json!("nvidia"))
    );
    let mut launched = spec(json!({}), json!({}), json!({}), Some(gpu));
    launched.app_config["provider_config"]["pod_template"] = json!("cad-workstation");
    launched.app_config["provider_config"]["pod_overlay"] = json!(
        "spec:\n  nodeSelector: {workload-type: cad-gpu}\n  containers: [{name: app, resources: {limits: {memory: 8Gi}}}]\n"
    );
    launch_on(&app, S, &launched, None)
        .await
        .expect("a session");
    fake.with(|state| {
        let pod = &state.posted[0];
        let (spec, app_container) = (&pod["spec"], &pod["spec"]["containers"][0]);
        // The session overlay over the session PodTemplate, then the app's PodTemplate and overlay, then the GPU option.
        assert_eq!((pod["metadata"]["labels"]["team"].clone(), pod["metadata"]["labels"]["tier"].clone()), (json!("a"), json!("desktop")));
        assert_eq!(spec["runtimeClassName"], "gvisor");
        assert_eq!(spec["nodeSelector"], json!({"pool": "desktops", "workload-type": "cad-gpu", "gpu": "l40s", "kubernetes.io/os": "linux"}));
        assert_eq!(spec["tolerations"], json!([{"key": "sealskin", "operator": "Exists"}]));
        assert_eq!(
            app_container["resources"],
            json!({
                "requests": {"cpu": "1", "memory": "1Gi", "ephemeral-storage": "4Gi"},
                "limits": {"cpu": "1200m", "ephemeral-storage": "4800Mi", "memory": "8Gi", "nvidia.com/gpu": 1},
            })
        );
        assert_eq!(app_container["image"], IMAGE);
        assert!(app_container["env"].as_array().expect("a list").contains(&json!({"name": "NVIDIA_DRIVER_CAPABILITIES", "value": "all"})));
        assert_eq!(spec["automountServiceAccountToken"], false);
        assert!(spec.get("serviceAccountName").is_none());
    });
    // An option taken out of the setting is gone at once.
    set(
        &app,
        &[
            ("kubernetes_session_overlay", SESSION_OVERLAY),
            ("kubernetes_gpu_options", ""),
        ],
    );
    let tttt = "tttttttttttttttttttttttttttttttttttt";
    match launch_on(&app, tttt, &launched, None).await {
        Err(LaunchError::Refused(status, detail)) => {
            assert_eq!(status.as_u16(), 400);
            assert!(detail.contains("'l40s'"), "{detail}");
        }
        other => panic!("a refusal, not {other:?}"),
    }
}

#[tokio::test]
async fn a_refused_overlay_stops_the_launch_and_nothing_else() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    let mut launched = spec(json!({}), json!({}), json!({}), None);
    launched.app_config["provider_config"]["pod_overlay"] =
        json!("spec: {volumes: [{name: s, secret: {secretName: tls}}]}");
    match launch_on(&app, S, &launched, None).await {
        Err(LaunchError::Refused(status, detail)) => {
            assert_eq!(status.as_u16(), 400);
            assert!(detail.contains("spec.volumes"), "{detail}");
        }
        other => panic!("a refusal, not {other:?}"),
    }
    // A session overlay that a node refuses stops launches, not the GPU scan or the exports.
    set(
        &app,
        &[(
            "kubernetes_session_overlay",
            "spec: {serviceAccountName: sealskin}",
        )],
    );
    let tttt = "tttttttttttttttttttttttttttttttttttt";
    match launch_on(
        &app,
        tttt,
        &spec(json!({}), json!({}), json!({}), None),
        None,
    )
    .await
    {
        Err(LaunchError::Refused(status, detail)) => {
            assert_eq!(status.as_u16(), 500);
            assert!(detail.contains("serviceAccountName"), "{detail}");
        }
        other => panic!("a refusal, not {other:?}"),
    }
    assert!(fake.with(|state| state.posted.is_empty()));
    fake.with(|state| state.nodes = vec![node(json!({}), json!({"nvidia.com/gpu": "1"}))]);
    gpus::detect(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(devices(&app), ["nvidia.com/gpu"]);
    fake.with(|state| {
        state.pod_status = json!({"phase": "Succeeded"});
        state.log = base64::engine::general_purpose::STANDARD.encode("tar bytes");
    });
    let data = images::export_web_client(&app, kube(&app), IMAGE, "/usr/share/selkies")
        .await
        .expect("an archive");
    assert_eq!(data, b"tar bytes");
}

#[tokio::test]
async fn gpu_options_of_the_setting_join_the_pod_templates() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    let template = |driver: &str| json!({"metadata": {"labels": {"sealskin.app/gpu": driver}}, "template": {"spec": {}}});
    fake.with(|state| {
        state.nodes = vec![node(json!({}), json!({"nvidia.com/gpu": "4"}))];
        state
            .pod_templates
            .insert("radeon".into(), template("amdgpu"));
        state.pod_templates.insert("l40s".into(), template("xe"));
    });
    set(
        &app,
        &[(
            "kubernetes_gpu_options",
            "- {name: l40s, driver: nvidia}\n- {name: arc, driver: xe}",
        )],
    );
    gpus::detect(&app, kube(&app)).await.expect("the GPUs");
    // An option of the setting takes the place of a PodTemplate of its name.
    let found: Vec<(Value, Value, bool)> = offered(&app)
        .iter()
        .map(|gpu| {
            (
                gpu["device"].clone(),
                gpu["driver"].clone(),
                gpu.get("option").is_some(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            (json!("arc"), json!("xe"), true),
            (json!("l40s"), json!("nvidia"), true),
            (json!("radeon"), json!("amdgpu"), false)
        ]
    );
    // Options stand while the templates cannot be listed, and the setting alone is offered when the Role withholds them.
    fake.with(|state| state.pod_templates_failure = Some(503));
    set(&app, &[("kubernetes_gpu_options", "")]);
    gpus::refresh(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(devices(&app), ["arc", "l40s", "radeon"]);
    fake.with(|state| state.pod_templates_failure = Some(403));
    set(
        &app,
        &[("kubernetes_gpu_options", "- {name: arc, driver: xe}")],
    );
    gpus::refresh(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(devices(&app), ["arc"]);
    // A refused setting offers none of its options; with neither source, the cluster is scanned.
    set(
        &app,
        &[("kubernetes_gpu_options", "- {name: auto, driver: nvidia}")],
    );
    gpus::refresh(&app, kube(&app)).await.expect("the GPUs");
    assert_eq!(devices(&app), ["nvidia.com/gpu"]);
}

#[tokio::test]
async fn the_session_overlays_pull_secrets_serve_the_registry() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    set(
        &app,
        &[(
            "kubernetes_session_overlay",
            "spec: {imagePullSecrets: [{name: regcred}]}",
        )],
    );
    fake.with(|state| {
        state.secrets.insert("regcred".into(), regcred());
    });
    let auths = images::registry_credentials(&app, kube(&app))
        .await
        .expect("credentials");
    assert_eq!(
        auths.get("registry.example"),
        Some(&("u".to_owned(), "p".to_owned()))
    );
}

#[tokio::test]
async fn a_vpn_session_keeps_its_spoke_key_in_a_secret_its_pod_owns() {
    let (fake, dir) = (Fake::default(), tempfile::tempdir().expect("a directory"));
    let (_stand, app) = started(&fake, dir.path(), &[]).await;
    let vpn = json!({"key": "k", "spoke": {
        "SPOKE_PRIVATE_KEY": "private-key", "SPOKE_ADDRESS": "10.231.4.5/32", "HUB_PUBLIC_KEY": "h",
        "HUB_ENDPOINT": "10.96.0.50:51820", "HUB_ADDRESS": "10.231.0.1", "LOCAL_CIDRS": "10.0.0.0/8",
        "SPOKE_PRESHARED_KEY": "preshared-key",
    }});
    launch_on(
        &app,
        S,
        &spec(json!({}), json!({}), json!({}), None),
        Some(&vpn),
    )
    .await
    .expect("a session");
    fake.with(|state| {
        let posted = state.posted[0].to_string();
        assert!(!posted.contains("private-key") && !posted.contains("preshared-key"), "the pod names the keys nowhere");
        let sidecar = &state.posted[0]["spec"]["initContainers"][0];
        let from_secret: Vec<(Value, Value)> = sidecar["env"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item.get("valueFrom").is_some())
            .map(|item| (item["name"].clone(), item["valueFrom"]["secretKeyRef"]["key"].clone()))
            .collect();
        assert_eq!(
            from_secret,
            [(json!("SPOKE_PRIVATE_KEY"), json!("SPOKE_PRIVATE_KEY")), (json!("SPOKE_PRESHARED_KEY"), json!("SPOKE_PRESHARED_KEY"))]
        );
        let secret = &state.secrets[&pods::spoke_secret_name(S)];
        assert_eq!(secret["stringData"], json!({"SPOKE_PRIVATE_KEY": "private-key", "SPOKE_PRESHARED_KEY": "preshared-key"}));
        assert_eq!(
            secret["metadata"]["ownerReferences"],
            json!([{"apiVersion": "v1", "kind": "Pod", "name": "sealskin-ssssssss-x1y2z", "uid": "uid-sealskin-ssssssss-x1y2z"}]),
            "the cluster removes it with the pod"
        );
        state.refuse_pods = true;
    });
    let tttt = "tttttttttttttttttttttttttttttttttttt";
    assert!(
        launch_on(
            &app,
            tttt,
            &spec(json!({}), json!({}), json!({}), None),
            Some(&vpn)
        )
        .await
        .is_err()
    );
    assert!(
        !fake.with(|state| state.secrets.contains_key(&pods::spoke_secret_name(tttt))),
        "a pod never made leaves no key behind"
    );
}

#[tokio::test]
async fn exec_sends_stdin_on_the_stream_and_never_in_the_url() {
    let stand = Stand::start(Arc::new(|_: &Call| {
        Answer::Exec("done".into(), String::new(), json!({"status": "Success"}))
    }))
    .await;
    let dir = tempfile::tempdir().expect("a directory");
    let client = stand.kube(dir.path());
    let out = client
        .exec(
            "hub",
            "gateway",
            &[
                "/usr/local/bin/sealskin-vpn",
                "peer",
                "pub",
                "10.231.0.9/32",
            ],
            Some("secret-key\n"),
        )
        .await
        .expect("an answer");
    assert_eq!(out, "done");
    let calls = stand.calls();
    let (call, stdin) = calls.last().expect("a call");
    assert_eq!(stdin.as_deref(), Some("secret-key\n"));
    assert!(
        call.target.contains("stdin=true")
            && !call.target.contains("secret-key")
            && call.target.contains("command=peer")
    );
    assert_eq!(call.authorization.as_deref(), Some("Bearer t0k3n"));
    // A command that fails is told by what it wrote to stderr.
    let failing = Stand::start(Arc::new(|_: &Call| {
        Answer::Exec(
            String::new(),
            "peer: not found\n".into(),
            json!({"status": "Failure", "message": "exit 127"}),
        )
    }))
    .await;
    let error = failing
        .kube(dir.path())
        .exec("hub", "gateway", &["x"], None)
        .await
        .expect_err("a failure");
    assert_eq!(
        (error.status, error.message.as_str()),
        (Some(500), "peer: not found")
    );
}

#[tokio::test]
async fn a_registry_credential_is_not_sent_on_to_another_origin() {
    let far = Stand::start(Arc::new(|_: &Call| Answer::Json(200, json!({})))).await;
    let to = format!("{}/v2/blob", far.base);
    let near = Stand::start(Arc::new(move |call: &Call| {
        if call.target.starts_with("/v2/manifest") {
            Answer::Redirect(to.clone())
        } else {
            Answer::Json(200, json!({}))
        }
    }))
    .await;
    let headers = [("Authorization", "Basic dTpw".to_owned())];
    let answer = crate::registries::distribution::ask(
        &crate::registries::distribution::pool(std::time::Duration::from_secs(15)),
        &hyper::Method::GET,
        &format!("{}/v2/manifest", near.base),
        &headers,
        std::time::Duration::from_secs(15),
    )
    .await
    .expect("an answer");
    assert_eq!(answer.status, 200);
    assert_eq!(
        near.calls()[0].0.authorization.as_deref(),
        Some("Basic dTpw")
    );
    assert_eq!(far.calls()[0].0.authorization, None);
}

#[tokio::test]
async fn an_exec_channel_that_does_not_open_gives_up_after_its_seconds() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let address = listener.local_addr().expect("an address");
    // Taken and never answered.
    let held = tokio::spawn(async move {
        let mut taken = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            taken.push(socket);
        }
    });
    let dir = tempfile::tempdir().expect("a directory");
    let token = dir.path().join("token");
    std::fs::write(&token, "t0k3n\n").expect("the token");
    let client = crate::kubernetes::Kube::new(
        &format!("http://{address}"),
        "team-a",
        rustls::RootCertStore::empty(),
        &token,
    );
    let started = std::time::Instant::now();
    let error = client
        .exec_within("pod", "app", &["true"], None, 0.2)
        .await
        .expect_err("no channel");
    assert_eq!(
        error.message,
        "exec in pod/app failed: timed out during opening handshake"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    held.abort();
}
