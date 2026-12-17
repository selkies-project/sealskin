// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pod overlays an administrator keeps in SealSkin for sessions on Kubernetes, checked as the
//! Python server's `pod_overlays` checks them: YAML of a pod template, a `metadata` and a `spec`,
//! of the fields listed here alone, each of its shape, so an overlay never does less than it says.

use serde_json::{Map, Value};

use crate::users::truthy;
use crate::yaml;

/// Pod template fields an overlay may hold.
const TEMPLATE_FIELDS: [&str; 2] = ["metadata", "spec"];
/// Metadata an overlay may give a session pod; both are maps of text.
const METADATA_FIELDS: [&str; 2] = ["labels", "annotations"];
/// Pod spec fields an overlay may set, with the shape each takes.
const SPEC_FIELDS: [(&str, Shape); 14] = [
    ("affinity", Shape::Map),
    ("containers", Shape::List),
    ("dnsConfig", Shape::Map),
    ("dnsPolicy", Shape::Text),
    ("hostAliases", Shape::List),
    ("imagePullSecrets", Shape::List),
    ("nodeSelector", Shape::Map),
    ("priorityClassName", Shape::Text),
    ("resourceClaims", Shape::List),
    ("runtimeClassName", Shape::Text),
    ("schedulerName", Shape::Text),
    ("securityContext", Shape::Map),
    ("tolerations", Shape::List),
    ("topologySpreadConstraints", Shape::List),
];
/// Fields of the session container `app`, the only one an overlay may name.
const CONTAINER_FIELDS: [(&str, Shape); 3] = [
    ("name", Shape::Text),
    ("resources", Shape::Map),
    ("securityContext", Shape::Map),
];

/// What a field holds: a map, text, or a list of maps.
#[derive(Clone, Copy)]
enum Shape {
    Map,
    Text,
    List,
}

fn text_map(value: &Value, place: &str) -> Result<(), String> {
    match value {
        Value::Object(map) if map.values().all(Value::is_string) => Ok(()),
        _ => Err(format!("{place} is a map of text to text")),
    }
}

fn refuse_unknown(found: &Map<String, Value>, allowed: &[&str], place: &str) -> Result<(), String> {
    let mut unknown: Vec<&String> = found
        .keys()
        .filter(|key| !allowed.contains(&key.as_str()))
        .collect();
    unknown.sort();
    match unknown.first() {
        Some(first) => Err(format!(
            "{place}.{first} is not a field a SealSkin pod overlay takes"
        )),
        None => Ok(()),
    }
}

fn check_shapes(
    found: &Map<String, Value>,
    shapes: &[(&str, Shape)],
    place: &str,
) -> Result<(), String> {
    for (key, shape) in shapes {
        let Some(value) = found.get(*key) else {
            continue;
        };
        let (fits, kind) = match shape {
            Shape::Map => (value.is_object(), "a map"),
            Shape::Text => (value.is_string(), "text"),
            Shape::List => (
                value
                    .as_array()
                    .is_some_and(|items| items.iter().all(Value::is_object)),
                "a list of maps",
            ),
        };
        if !fits {
            return Err(format!("{place}.{key} is {kind}"));
        }
    }
    Ok(())
}

/// A falsy value as `value or {}` reads it: an empty map.
fn or_empty(value: Option<&Value>) -> Value {
    value
        .filter(|value| truthy(Some(value)))
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()))
}

/// A parsed overlay as a pod template, `{}` for none, or why it is refused.
///
/// # Errors
///
/// Anything but a pod template of the fields this module lists.
pub fn check_overlay(data: &Value, place: &str) -> Result<Value, String> {
    let data = match data {
        Value::Null => return Ok(Value::Object(Map::new())),
        Value::Object(data) => data,
        _ => {
            return Err(format!(
                "{place} is a pod template, a map with `metadata` and `spec`"
            ));
        }
    };
    refuse_unknown(data, &TEMPLATE_FIELDS, place)?;
    let metadata = or_empty(data.get("metadata"));
    let Value::Object(metadata) = metadata else {
        return Err(format!("{place}.metadata is a map"));
    };
    refuse_unknown(&metadata, &METADATA_FIELDS, &format!("{place}.metadata"))?;
    for key in METADATA_FIELDS {
        if let Some(value) = metadata.get(key) {
            text_map(value, &format!("{place}.metadata.{key}"))?;
        }
    }
    let spec = or_empty(data.get("spec"));
    let Value::Object(spec) = spec else {
        return Err(format!("{place}.spec is a map"));
    };
    let spec_fields: Vec<&str> = SPEC_FIELDS.iter().map(|(name, _)| *name).collect();
    refuse_unknown(&spec, &spec_fields, &format!("{place}.spec"))?;
    let containers = spec
        .get("containers")
        .filter(|containers| truthy(Some(containers)))
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let alone = || format!("{place}.spec.containers holds the session container `app` alone");
    let Value::Array(containers) = containers else {
        return Err(alone());
    };
    if containers.len() > 1 {
        return Err(alone());
    }
    let container_fields: Vec<&str> = CONTAINER_FIELDS.iter().map(|(name, _)| *name).collect();
    for container in &containers {
        let Some(container) = container
            .as_object()
            .filter(|container| container.get("name").and_then(Value::as_str) == Some("app"))
        else {
            return Err(alone());
        };
        let place = format!("{place}.spec.containers.app");
        refuse_unknown(container, &container_fields, &place)?;
        check_shapes(container, &CONTAINER_FIELDS, &place)?;
    }
    check_shapes(&spec, &SPEC_FIELDS, &format!("{place}.spec"))?;
    if let Some(selector) = spec.get("nodeSelector") {
        text_map(selector, &format!("{place}.spec.nodeSelector"))?;
    }
    let secrets = spec
        .get("imagePullSecrets")
        .filter(|secrets| truthy(Some(secrets)))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for entry in secrets {
        let named = entry.as_object().is_some_and(|entry| {
            entry.len() == 1
                && entry
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| !name.is_empty())
        });
        if !named {
            return Err(format!(
                "{place}.spec.imagePullSecrets names each Secret as `name: <secret>`"
            ));
        }
    }
    let mut template = Map::new();
    for (key, value) in [("metadata", metadata), ("spec", spec)] {
        if !value.is_empty() {
            template.insert(key.into(), Value::Object(value));
        }
    }
    Ok(Value::Object(template))
}

/// An overlay typed into a setting, `{}` for an empty one.
///
/// # Errors
///
/// Text that is not YAML, or an overlay [`check_overlay`] refuses.
pub fn parse_overlay(text: &str, place: &str) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let data = yaml::parse(text).map_err(|error| format!("{place} is not YAML: {error}"))?;
    check_overlay(&data, place)
}

/// The GPU options typed into `kubernetes_gpu_options`: a list of a `name`, a kernel `driver`,
/// and a `template` overlay each, none for empty text.
///
/// # Errors
///
/// Text that is not such a list, a name used twice or kept by the launcher (`auto`), or a template
/// [`check_overlay`] refuses.
pub fn parse_gpu_options(text: &str) -> Result<Vec<Value>, String> {
    static NAME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[a-z0-9]([-a-z0-9.]{0,61}[a-z0-9])?$").expect("a pattern")
    });
    static DRIVER: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^[a-z0-9_-]{1,32}$").expect("a pattern"));
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let data =
        yaml::parse(text).map_err(|error| format!("the GPU options are not YAML: {error}"))?;
    let entries = match data {
        Value::Null => return Ok(Vec::new()),
        Value::Array(entries) => entries,
        _ => {
            return Err(
                "the GPU options are a list, each a `name`, a `driver`, and a `template`".into(),
            );
        }
    };
    let mut options: Vec<Value> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let place = format!("GPU option {}", index + 1);
        let Value::Object(entry) = entry else {
            return Err(format!(
                "{place} is a map with `name`, `driver`, and `template`"
            ));
        };
        let mut unknown: Vec<&String> = entry
            .keys()
            .filter(|key| !["name", "driver", "template"].contains(&key.as_str()))
            .collect();
        unknown.sort();
        if let Some(first) = unknown.first() {
            return Err(format!("{place}.{first} is not a field a GPU option takes"));
        }
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| NAME.is_match(name) && *name != "auto")
            .ok_or_else(|| {
                format!(
                    "{place} needs a `name` of lowercase letters, digits, '-' and '.', other than 'auto'"
                )
            })?;
        if options.iter().any(|option| option["name"] == name) {
            return Err(format!("the GPU option '{name}' is named twice"));
        }
        let driver = entry
            .get("driver")
            .and_then(Value::as_str)
            .filter(|driver| DRIVER.is_match(driver))
            .ok_or_else(|| {
                format!(
                    "GPU option '{name}' needs the GPU's kernel `driver`, as `nvidia` or `amdgpu`"
                )
            })?;
        let template = check_overlay(
            entry.get("template").unwrap_or(&Value::Null),
            &format!("GPU option '{name}'.template"),
        )?;
        let mut option = Map::new();
        option.insert("name".into(), Value::from(name));
        option.insert("driver".into(), Value::from(driver));
        option.insert("template".into(), template);
        options.push(Value::Object(option));
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PLACED: &str = "\nmetadata:\n  labels: {team: a}\n  annotations: {note: x}\nspec:\n  runtimeClassName: gvisor\n  priorityClassName: opportunistic\n  nodeSelector: {pool: desktops}\n  tolerations: [{key: desktops, operator: Exists}]\n  affinity: {nodeAffinity: {}}\n  topologySpreadConstraints: []\n  securityContext: {fsGroup: 1000}\n  dnsPolicy: ClusterFirst\n  hostAliases: [{ip: 10.0.0.1, hostnames: [db]}]\n  imagePullSecrets: [{name: regcred}]\n  resourceClaims: [{name: gpu, resourceClaimTemplateName: l40}]\n  containers:\n  - name: app\n    resources:\n      requests: {cpu: \"1\", memory: 2Gi, ephemeral-storage: 4Gi}\n      limits: {cpu: 1200m, memory: 2Gi, ephemeral-storage: 4800Mi}\n    securityContext: {allowPrivilegeEscalation: false}\n";

    /// The cases of the Python server's `test_pod_overlays.py` that check an overlay.
    #[test]
    fn an_overlay_takes_the_fields_it_lists_alone() {
        let placed = parse_overlay(PLACED, "overlay").expect("an overlay");
        assert_eq!(
            placed["metadata"],
            json!({"labels": {"team": "a"}, "annotations": {"note": "x"}})
        );
        assert_eq!(placed["spec"]["runtimeClassName"], json!("gvisor"));
        assert_eq!(
            placed["spec"]["containers"][0]["resources"]["limits"]["memory"],
            json!("2Gi")
        );
        for empty in ["", "  \n", "spec: {}", "~"] {
            assert_eq!(parse_overlay(empty, "overlay"), Ok(json!({})), "{empty}");
        }
        for (text, part) in [
            // test_an_overlay_of_the_wrong_shape_is_refused
            ("spec: {containers: [{name: sidecar}]}", "`app` alone"),
            (
                "spec: {containers: [{name: app}, {name: app}]}",
                "`app` alone",
            ),
            ("spec: {containers: {name: app}}", "`app` alone"),
            ("spec: {containers: [{resources: {}}]}", "`app` alone"),
            ("metadata: {labels: {team: 1}}", "map of text"),
            ("metadata: {annotations: [a]}", "map of text"),
            ("spec: [runtimeClassName]", "spec is a map"),
            ("metadata: x", "metadata is a map"),
            ("- spec: {}", "is a pod template"),
            ("spec: {runtimeClassName: [", "is not YAML"),
            // test_a_field_of_the_wrong_shape_is_refused
            (
                "spec: {imagePullSecrets: [regcred]}",
                "imagePullSecrets is a list of maps",
            ),
            (
                "spec: {imagePullSecrets: [{name: regcred, key: x}]}",
                "`name: <secret>`",
            ),
            ("spec: {imagePullSecrets: [{name: ''}]}", "`name: <secret>`"),
            (
                "spec: {imagePullSecrets: {name: regcred}}",
                "imagePullSecrets is a list of maps",
            ),
            (
                "spec: {tolerations: [desktops]}",
                "tolerations is a list of maps",
            ),
            ("spec: {nodeSelector: [pool]}", "nodeSelector is a map"),
            ("spec: {nodeSelector: {pool: 1}}", "map of text"),
            (
                "spec: {runtimeClassName: [gvisor]}",
                "runtimeClassName is text",
            ),
            ("spec: {affinity: preferred}", "affinity is a map"),
            (
                "spec: {containers: [{name: app, resources: 4Gi}]}",
                "app.resources is a map",
            ),
            (
                "spec: {containers: [{name: app, securityContext: [x]}]}",
                "app.securityContext is a map",
            ),
        ] {
            let refused = parse_overlay(text, "overlay").expect_err(text);
            assert!(refused.contains(part), "{text}: {refused}");
        }
    }

    #[test]
    fn an_overlay_refuses_a_field_by_name() {
        for (text, named) in [
            (
                "spec: {volumes: [{name: s, secret: {secretName: tls}}]}",
                "spec.volumes",
            ),
            (
                "spec: {serviceAccountName: sealskin}",
                "spec.serviceAccountName",
            ),
            ("spec: {serviceAccount: sealskin}", "spec.serviceAccount"),
            (
                "spec: {automountServiceAccountToken: true}",
                "spec.automountServiceAccountToken",
            ),
            (
                "spec: {initContainers: [{name: i, image: busybox}]}",
                "spec.initContainers",
            ),
            (
                "spec: {containers: [{name: app, env: [{name: A, valueFrom: {secretKeyRef: {name: s, key: k}}}]}]}",
                "app.env",
            ),
            (
                "spec: {containers: [{name: app, envFrom: [{secretRef: {name: s}}]}]}",
                "app.envFrom",
            ),
            (
                "spec: {containers: [{name: app, volumeMounts: [{name: s, mountPath: /s}]}]}",
                "app.volumeMounts",
            ),
            (
                "spec: {containers: [{name: app, image: other}]}",
                "app.image",
            ),
            (
                "spec: {containers: [{name: app, command: [sh]}]}",
                "app.command",
            ),
            ("spec: {hostNetwork: true}", "spec.hostNetwork"),
            ("spec: {hostPID: true}", "spec.hostPID"),
            ("spec: {nodeName: node-a}", "spec.nodeName"),
            ("spec: {restartPolicy: Always}", "spec.restartPolicy"),
            ("kind: Pod", "overlay.kind"),
            ("metadata: {name: x}", "metadata.name"),
            (
                "metadata: {ownerReferences: []}",
                "metadata.ownerReferences",
            ),
        ] {
            let refused = parse_overlay(text, "overlay").expect_err(text);
            assert!(
                refused.contains("is not a field a SealSkin pod overlay takes")
                    && refused.contains(named),
                "{text}: {refused}"
            );
        }
    }

    #[test]
    fn gpu_options_are_named_overlays_with_a_driver() {
        let options = parse_gpu_options(
            "\n- name: l40s\n  driver: nvidia\n  template:\n    spec:\n      nodeSelector: {nvidia.com/gpu.product: NVIDIA-L40S}\n      containers: [{name: app, resources: {limits: {nvidia.com/gpu: 1}}}]\n- name: radeon.w7900\n  driver: amdgpu\n",
        )
        .expect("options");
        let named: Vec<(&Value, &Value)> = options
            .iter()
            .map(|option| (&option["name"], &option["driver"]))
            .collect();
        assert_eq!(
            named,
            [
                (&json!("l40s"), &json!("nvidia")),
                (&json!("radeon.w7900"), &json!("amdgpu"))
            ]
        );
        assert_eq!(
            options[0]["template"]["spec"]["nodeSelector"],
            json!({"nvidia.com/gpu.product": "NVIDIA-L40S"})
        );
        assert_eq!(options[1]["template"], json!({}));
        assert_eq!(parse_gpu_options(""), Ok(Vec::new()));
        assert_eq!(parse_gpu_options("[]"), Ok(Vec::new()));
    }

    #[test]
    fn gpu_options_of_the_wrong_shape_are_refused() {
        for (text, message) in [
            ("name: l40s", "are a list"),
            ("- l40s", "is a map"),
            (
                "- {name: l40s, driver: nvidia, count: 2}",
                "count is not a field",
            ),
            ("- {driver: nvidia}", "needs a `name`"),
            // The launcher's own words, a device on another node, and anything a PodTemplate could not be called.
            ("- {name: auto, driver: nvidia}", "other than 'auto'"),
            ("- {name: l40s@node-a, driver: nvidia}", "needs a `name`"),
            ("- {name: nvidia.com/gpu, driver: nvidia}", "needs a `name`"),
            ("- {name: L40S, driver: nvidia}", "needs a `name`"),
            (
                "- {name: l40s, driver: nvidia}\n- {name: l40s, driver: nvidia}",
                "named twice",
            ),
            ("- {name: l40s}", "kernel `driver`"),
            ("- {name: l40s, driver: NVIDIA Corp}", "kernel `driver`"),
            (
                "- {name: l40s, driver: nvidia, template: {spec: {volumes: []}}}",
                "'l40s'.template.spec.volumes",
            ),
            ("- [", "not YAML"),
        ] {
            let refused = parse_gpu_options(text).expect_err(text);
            assert!(refused.contains(message), "{text}: {refused}");
        }
    }
}
