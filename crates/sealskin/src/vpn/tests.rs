// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::io::Write as _;

use super::*;

const OVPN_BODY: &str = "client\ndev tun\nproto udp\nresolv-retry infinite\nremote-random\nnobind\npersist-key\nauth-user-pass\ncipher AES-256-GCM\nverb 3\n<ca>\n-----BEGIN CERTIFICATE-----\nMIIFCjCCAvKgAwIBAgIBATANBgkqhkiG9w0BAQ0FADA5\n-----END CERTIFICATE-----\n</ca>\n<tls-auth>\n-----BEGIN OpenVPN Static key V1-----\ne685bdaf659a25a200e2b9e39e51ff03\n-----END OpenVPN Static key V1-----\n</tls-auth>\nkey-direction 1\n";

const WG_INTERFACE: &str = "[Interface]\nPrivateKey = cGVlci1wcml2YXRlLWtleS1wZWVyLXByaXZhdGUta2V5MQ=\nAddress = 10.64.0.5/32\nDNS = 10.64.0.1\n";

fn zipped(files: &[(&str, String)]) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    for (name, content) in files {
        archive
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .expect("a member");
        archive.write_all(content.as_bytes()).expect("written");
    }
    archive.finish().expect("an archive").into_inner()
}

fn nord(servers: &[&str]) -> Vec<u8> {
    let mut files = Vec::new();
    for server in servers {
        files.push((
            format!("ovpn_udp/{server}.example.com.udp.ovpn"),
            format!("# comment\nremote {server}.example.com 1194\n{OVPN_BODY}"),
        ));
        files.push((
            format!("ovpn_tcp/{server}.example.com.tcp.ovpn"),
            format!(
                "remote {server}.example.com 443\nproto tcp\n{}",
                OVPN_BODY.replace("proto udp", "proto tcp")
            ),
        ));
    }
    let borrowed: Vec<(&str, String)> = files
        .iter()
        .map(|(name, content)| (name.as_str(), content.clone()))
        .collect();
    zipped(&borrowed)
}

fn import(
    kept: &mut Map<String, Value>,
    name: &str,
    filename: &str,
    data: &[u8],
    username: &str,
) -> Result<Vec<Map<String, Value>>, EditRefused> {
    let import = Import {
        name: name.into(),
        username: username.into(),
        password: if username.is_empty() {
            String::new()
        } else {
            "pw".into()
        },
        users: vec!["all".into()],
        groups: vec!["all".into()],
        kind: None,
    };
    import_profiles(kept, &import, filename, data, "")
}

fn mesh(name: &str, url: &str, key: &str, egress: &str, exit_node: &str) -> Mesh {
    Mesh {
        name: name.into(),
        control_url: url.into(),
        join_key: key.into(),
        direct: true,
        egress: egress.into(),
        exit_node: exit_node.into(),
        users: vec!["all".into()],
        groups: vec!["all".into()],
        kind: "tailscale".into(),
        ..Mesh::default()
    }
}

fn why(refused: EditRefused) -> String {
    match refused {
        EditRefused::Refused(Refused(why))
        | EditRefused::Invalid(why)
        | EditRefused::Broken(why) => why,
        EditRefused::Unusable(Unusable(why)) => why,
    }
}

fn changes(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("an object")
}

#[test]
fn a_provider_bundle_is_one_template_with_an_endpoint_per_file_and_protocol() {
    let groups = parse_bundle("ovpn.zip", &nord(&["us100", "us101", "de200"])).expect("parsed");
    let [group] = groups.as_slice() else {
        panic!("one group")
    };
    assert!(group.kind == "openvpn" && group.needs_credentials);
    assert!(
        !group.template.contains("remote ")
            && !group.template.contains("proto ")
            && !group.template.contains("remote-random")
    );
    assert!(group.template.contains("<ca>") && group.template.contains("auth-user-pass\n"));
    let labels: Vec<(&str, i64)> = group
        .endpoints
        .iter()
        .map(|e| (e.label.as_str(), e.port))
        .collect();
    assert_eq!(
        labels,
        [
            ("de200.example.com:443/tcp", 443),
            ("us100.example.com:443/tcp", 443),
            ("us101.example.com:443/tcp", 443),
            ("de200.example.com:1194/udp", 1194),
            ("us100.example.com:1194/udp", 1194),
            ("us101.example.com:1194/udp", 1194),
        ]
    );
}

#[test]
fn imported_profiles_are_named_after_the_upload_and_need_their_credentials() {
    let mut kept = Map::new();
    let refused =
        import(&mut kept, "Nord", "ovpn.zip", &nord(&["us100"]), "").expect_err("refused");
    assert!(why(refused).contains("username and password"));
    let records =
        import(&mut kept, "Nord", "ovpn.zip", &nord(&["us100"]), "svc").expect("imported");
    let [record] = records.as_slice() else {
        panic!("one record")
    };
    assert_eq!(record["name"], "Nord");
    assert_eq!(record["published"], json!([]));
    assert_eq!(record["users"], json!(["all"]));
    assert_eq!(secret(record, "").expect("readable")["username"], "svc");
    assert_eq!(
        kept.keys().collect::<Vec<_>>(),
        [record["id"].as_str().expect("an id")]
    );
}

#[test]
fn one_file_with_repeated_remotes_gives_distinct_endpoints_labelled_by_port() {
    let text = "client\nremote vpn.example.com 1194 udp\nremote vpn.example.com 1194 udp\nremote vpn.example.com 443 tcp\n<ca>\nx\n</ca>\n";
    let groups = parse_bundle("profile.ovpn", text.as_bytes()).expect("parsed");
    let found: Vec<(&str, i64, &str, &str)> = groups[0]
        .endpoints
        .iter()
        .map(|e| (e.host.as_str(), e.port, e.proto.as_str(), e.label.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            ("vpn.example.com", 1194, "udp", "vpn.example.com:1194/udp"),
            ("vpn.example.com", 443, "tcp", "vpn.example.com:443/tcp"),
        ]
    );
    assert!(!groups[0].needs_credentials);
}

#[test]
fn split_certificate_files_are_inlined_from_the_bundle_and_a_missing_one_refused() {
    let files = [
        ("OpenVPN256/openvpn.ovpn", "client\nremote 1.2.3.4 443\nproto tcp\nca ca.crt\ncert client.crt\nkey client.key\ntls-auth ta.key 1\n".to_owned()),
        ("OpenVPN256/ca.crt", "CA\n".to_owned()),
        ("OpenVPN256/client.crt", "CERT\n".to_owned()),
        ("OpenVPN256/client.key", "KEY\n".to_owned()),
        ("OpenVPN256/ta.key", "TA\n".to_owned()),
    ];
    let groups = parse_bundle("cyberghost.zip", &zipped(&files)).expect("parsed");
    let template = &groups[0].template;
    assert!(template.contains("<ca>\nCA\n</ca>") && template.contains("<key>\nKEY\n</key>"));
    assert!(template.contains("<tls-auth>\nTA\n</tls-auth>\nkey-direction 1"));
    assert!(!template.contains("ca ca.crt"));
    assert_eq!(groups[0].endpoints[0].label, "openvpn");
    let refused =
        parse_bundle("x.ovpn", b"client\nremote a.b 1194\nca missing.crt\n").expect_err("refused");
    assert!(why(refused).contains("not in the upload"));
}

#[test]
fn wireguard_files_sharing_an_interface_are_one_profile_with_a_peer_each() {
    let files = [
        (
            "se-sto-001.conf",
            format!(
                "{WG_INTERFACE}\n[Peer]\nPublicKey = peer1\nPresharedKey = psk1\nAllowedIPs = 0.0.0.0/0\nEndpoint = 185.1.1.1:51820\n"
            ),
        ),
        (
            "se-sto-002.conf",
            format!(
                "{WG_INTERFACE}[Peer]\nPublicKey = peer2\nAllowedIPs = 0.0.0.0/0,::/0\nEndpoint = [2a03::1]:51820\n"
            ),
        ),
    ];
    let groups = parse_bundle("mullvad.zip", &zipped(&files)).expect("parsed");
    let [group] = groups.as_slice() else {
        panic!("one group")
    };
    assert_eq!(group.kind, "wireguard");
    assert_eq!(
        group.template,
        "PrivateKey = cGVlci1wcml2YXRlLWtleS1wZWVyLXByaXZhdGUta2V5MQ=\nAddress = 10.64.0.5/32\nDNS = 10.64.0.1\n"
    );
    let found: Vec<(&str, i64, &str, &str, &str)> = group
        .endpoints
        .iter()
        .map(|e| {
            (
                e.host.as_str(),
                e.port,
                e.public_key.as_str(),
                e.preshared_key.as_str(),
                e.label.as_str(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("185.1.1.1", 51820, "peer1", "psk1", "se-sto-001"),
            ("2a03::1", 51820, "peer2", "", "se-sto-002"),
        ]
    );
    let mut kept = Map::new();
    let records =
        import(&mut kept, "Mullvad", "mullvad.zip", &zipped(&files), "").expect("imported");
    let first = records[0]["endpoints"][0].clone();
    assert_eq!(
        secret(&records[0], "").expect("readable")["preshared_keys"],
        json!({ first["id"].as_str().expect("an id"): "psk1" })
    );
    assert!(first.get("preshared_key").is_none());
}

#[test]
fn wireguard_files_with_their_own_keys_are_profiles_of_their_own() {
    let files = [
        (
            "a.conf",
            format!("{WG_INTERFACE}[Peer]\nPublicKey = p\nEndpoint = h:1\n"),
        ),
        (
            "b.conf",
            format!(
                "{}[Peer]\nPublicKey = p\nEndpoint = h:1\n",
                WG_INTERFACE.replace("MQ=", "Mg=")
            ),
        ),
    ];
    assert_eq!(
        parse_bundle("proton.zip", &zipped(&files))
            .expect("parsed")
            .len(),
        2
    );
    let mut kept = Map::new();
    let mut names: Vec<String> = import(&mut kept, "Proton", "proton.zip", &zipped(&files), "")
        .expect("imported")
        .iter()
        .map(|record| record["name"].as_str().unwrap_or_default().to_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["Proton a", "Proton b"]);
}

#[test]
fn the_chosen_type_must_match_the_config_and_an_upload_needs_a_config() {
    let mut kept = Map::new();
    let mut asked = Import {
        name: "Nord".into(),
        username: "u".into(),
        password: "p".into(),
        kind: Some("wireguard".into()),
        ..Import::default()
    };
    let refused =
        import_profiles(&mut kept, &asked, "ovpn.zip", &nord(&["us1"]), "").expect_err("refused");
    assert!(
        why(refused.clone()).contains("is an OpenVPN config; pick that type"),
        "{refused:?}"
    );
    asked.kind = Some("openvpn".into());
    let records =
        import_profiles(&mut kept, &asked, "ovpn.zip", &nord(&["us1"]), "").expect("imported");
    assert_eq!(records[0]["kind"], "openvpn");
    let refused =
        parse_bundle("readme.zip", &zipped(&[("readme.txt", "hi".into())])).expect_err("refused");
    assert!(why(refused).starts_with("Nothing in the upload"));
}

#[test]
fn secrets_are_sealed_under_the_store_key_and_survive_a_save() {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("vpn_profiles.yml");
    let profiles = Profiles::load(&path).expect("readable");
    let asked = Import {
        name: "Office".into(),
        username: "u".into(),
        password: "p".into(),
        ..Import::default()
    };
    let record = {
        let mut kept = profiles.write();
        let records = import_profiles(
            &mut kept,
            &asked,
            "a.ovpn",
            b"client\nremote a.b 1194\nauth-user-pass\n<ca>\nx\n</ca>\n",
            "cluster-secret",
        )
        .expect("imported");
        profiles.save(&kept).expect("saved");
        records[0].clone()
    };
    assert!(record.get("secret").is_none());
    assert_eq!(
        record["sealed"]["key_id"],
        json!(filecrypt::key_id("cluster-secret"))
    );
    assert_eq!(
        Value::Object(secret(&record, "cluster-secret").expect("readable")),
        json!({ "template": "client\nauth-user-pass\n<ca>\nx\n</ca>\n", "preshared_keys": {}, "username": "u", "password": "p" })
    );
    let written = std::fs::read_to_string(&path).expect("written");
    assert!(!written.contains("auth-user-pass") && !written.contains("u\n"));
    let again = Profiles::load(&path).expect("readable");
    let kept = again.read();
    let loaded = kept[record["id"].as_str().expect("an id")]
        .as_object()
        .expect("a record");
    assert!(readable(loaded, "cluster-secret"));
    assert!(!readable(loaded, "another-secret"));
}

#[test]
fn update_changes_what_was_given_and_refuses_unknown_endpoints() {
    let mut kept = Map::new();
    let mut record = import(&mut kept, "Nord", "ovpn.zip", &nord(&["us1"]), "u")
        .expect("imported")
        .remove(0);
    let endpoint_id = record["endpoints"][0]["id"]
        .as_str()
        .expect("an id")
        .to_owned();
    update_profile(
        &mut record,
        &changes(json!({ "name": "Work", "max_tunnels": 3, "labels": { endpoint_id: "Chicago" }, "username": "u2", "password": "p2" })),
        "",
    )
    .expect("changed");
    assert_eq!(
        (
            record["name"].clone(),
            record["max_tunnels"].clone(),
            record["revision"].clone()
        ),
        (json!("Work"), json!(3), json!(2))
    );
    assert_eq!(record["endpoints"][0]["label"], "Chicago");
    assert_eq!(secret(&record, "").expect("readable")["password"], "p2");
    assert_eq!(
        update_profile(&mut record, &changes(json!({ "published": ["nope"] })), ""),
        Err(EditRefused::Refused(Refused(
            "Unknown endpoint: nope".into()
        )))
    );
    let shown = view(&record, Vec::new(), "");
    assert_eq!(
        (
            shown["has_credentials"].clone(),
            shown["needs_credentials"].clone()
        ),
        (json!(true), json!(true))
    );
}

#[test]
fn endpoints_are_edited_added_and_removed_in_place() {
    let mut kept = Map::new();
    let text = format!(
        "{WG_INTERFACE}[Peer]\nPublicKey = p1\nPresharedKey = psk1\nEndpoint = 1.1.1.1:51820\n[Peer]\nPublicKey = p2\nEndpoint = 2.2.2.2:51820\n"
    );
    let mut record = import(&mut kept, "Mullvad", "a.conf", text.as_bytes(), "")
        .expect("imported")
        .remove(0);
    let (first, second) = (
        record["endpoints"][0]["id"].clone(),
        record["endpoints"][1]["id"].clone(),
    );
    update_profile(
        &mut record,
        &changes(json!({ "published": [second, first] })),
        "",
    )
    .expect("changed");
    let edits = json!([
        { "id": first, "label": "Stockholm", "host": "1.1.1.1", "port": 51821, "public_key": "p1", "preshared_key": null },
        { "id": "new-1", "host": "3.3.3.3", "port": 51820, "public_key": "p3", "preshared_key": "psk3", "label": "" },
    ]);
    // A new endpoint is published in the same save under the id the editor gave it.
    update_profile(
        &mut record,
        &changes(json!({ "endpoints": edits, "published": ["new-1", first] })),
        "",
    )
    .expect("changed");
    let (kept_one, new) = (
        record["endpoints"][0].clone(),
        record["endpoints"][1].clone(),
    );
    assert_eq!(
        (
            kept_one["id"].clone(),
            kept_one["label"].clone(),
            kept_one["port"].clone()
        ),
        (first.clone(), json!("Stockholm"), json!(51821))
    );
    assert_eq!(
        (
            new["label"].clone(),
            new["public_key"].clone(),
            new["proto"].clone()
        ),
        (json!("3.3.3.3"), json!("p3"), json!("udp"))
    );
    assert_ne!(new["id"], "new-1");
    let mut keys = Map::new();
    keys.insert(first.as_str().expect("an id").into(), json!("psk1"));
    keys.insert(new["id"].as_str().expect("an id").into(), json!("psk3"));
    assert_eq!(
        secret(&record, "").expect("readable")["preshared_keys"],
        Value::Object(keys)
    );
    assert_eq!(record["published"], json!([new["id"], first]));
    let flags: Vec<Value> = view(&record, Vec::new(), "")["endpoints"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|e| e["has_preshared_key"].clone())
        .collect();
    assert_eq!(flags, [json!(true), json!(true)]);
    update_profile(&mut record, &changes(json!({ "endpoints": [{ "id": first, "host": "1.1.1.1", "port": 51821, "public_key": "p1", "preshared_key": "" }] })), "").expect("changed");
    assert_eq!(
        secret(&record, "").expect("readable")["preshared_keys"],
        json!({})
    );
    let refused = update_profile(
        &mut record,
        &changes(json!({ "endpoints": [{ "host": "h", "port": 1 }] })),
        "",
    )
    .expect_err("refused");
    assert!(matches!(refused, EditRefused::Refused(Refused(why)) if why.contains("public key")));
}

#[test]
fn endpoints_are_added_from_another_upload_of_the_same_kind() {
    let mut kept = Map::new();
    let mut record = import(&mut kept, "Nord", "ovpn.zip", &nord(&["us1"]), "u")
        .expect("imported")
        .remove(0);
    assert_eq!(
        add_endpoints(&mut record, "more.zip", &nord(&["us1", "de1"]), ""),
        Ok(2)
    );
    let mut labels: Vec<String> = endpoints(&record)
        .iter()
        .map(|e| e["label"].as_str().unwrap_or_default().to_owned())
        .collect();
    labels.sort();
    assert_eq!(
        labels,
        [
            "de1.example.com:1194/udp",
            "de1.example.com:443/tcp",
            "us1.example.com:1194/udp",
            "us1.example.com:443/tcp"
        ]
    );
    let other = format!("{WG_INTERFACE}[Peer]\nPublicKey = p\nEndpoint = h:1\n");
    let refused = add_endpoints(&mut record, "a.conf", other.as_bytes(), "").expect_err("refused");
    assert!(
        matches!(refused, EditRefused::Refused(Refused(why)) if why.contains("not an OpenVPN config"))
    );
}

#[test]
fn a_mesh_profile_is_the_plane_its_address_and_a_key() {
    let mut kept = Map::new();
    let record = import_mesh(
        &mut kept,
        &mesh(
            "Tailnet",
            "https://headscale.example.com",
            "tskey-auth-abc",
            "direct",
            "",
        ),
        "",
    )
    .expect("made");
    let endpoint = &record["endpoints"][0];
    assert_eq!(record["kind"], "tailscale");
    assert_eq!(record["control_url"], "https://headscale.example.com");
    assert_eq!(
        (
            endpoint["host"].clone(),
            endpoint["port"].clone(),
            endpoint["proto"].clone()
        ),
        (json!("headscale.example.com"), json!(443), json!("tcp"))
    );
    assert_eq!(record["published"], json!([endpoint["id"]]));
    assert_eq!(record["needs_credentials"], json!(false));
    let shown = view(&record, Vec::new(), "");
    assert_eq!(shown["control_url"], "https://headscale.example.com");
    // The key is a secret like a provider's password: it is kept, and the view never carries it.
    assert_eq!(
        secret(&record, "").expect("readable")["join_key"],
        "tskey-auth-abc"
    );
    assert!(!shown.to_string().contains("tskey"));
    let lab = import_mesh(
        &mut kept,
        &mesh("Lab", "http://192.168.1.225:8080", "key", "direct", ""),
        "",
    )
    .expect("made");
    assert_eq!(
        (
            lab["endpoints"][0]["host"].clone(),
            lab["endpoints"][0]["port"].clone()
        ),
        (json!("192.168.1.225"), json!(8080))
    );
    let plain = import_mesh(
        &mut kept,
        &mesh("Plain", "http://plane.example.com", "key", "direct", ""),
        "",
    )
    .expect("made");
    assert_eq!(plain["endpoints"][0]["port"], 80);
    for (url, key) in [
        ("headscale.example.com", "k"),
        ("ftp://plane.example.com", "k"),
        ("https://", "k"),
        ("https://plane.example.com", "  "),
    ] {
        assert!(
            import_mesh(&mut kept, &mesh("Bad", url, key, "direct", ""), "").is_err(),
            "{url}"
        );
    }
}

#[test]
fn leaving_by_a_peer_needs_a_peer_to_name_and_an_edit_changes_the_way_out() {
    let mut kept = Map::new();
    assert!(
        import_mesh(
            &mut kept,
            &mesh("Nameless", "https://plane.example.com", "k", "exit", ""),
            ""
        )
        .is_err()
    );
    assert!(
        import_mesh(
            &mut kept,
            &mesh(
                "Unknown way",
                "https://plane.example.com",
                "k",
                "sideways",
                ""
            ),
            ""
        )
        .is_err()
    );
    let mut record = import_mesh(
        &mut kept,
        &mesh("Tailnet", "https://plane.example.com", "k", "direct", ""),
        "",
    )
    .expect("made");
    assert!(update_profile(&mut record, &changes(json!({ "egress": "exit" })), "").is_err());
    // Refused before anything was written, so the profile is what it was.
    assert_eq!(view(&record, Vec::new(), "")["mesh_egress"], "direct");
    update_profile(
        &mut record,
        &changes(json!({ "egress": "exit", "exit_node": "  egress-ams  " })),
        "",
    )
    .expect("changed");
    assert_eq!(
        (
            record["mesh_egress"].clone(),
            record["mesh_exit_node"].clone()
        ),
        (json!("exit"), json!("egress-ams"))
    );
    update_profile(&mut record, &changes(json!({ "egress": "mesh" })), "").expect("changed");
    assert_eq!(
        (
            record["mesh_egress"].clone(),
            record["mesh_exit_node"].clone()
        ),
        (json!("mesh"), json!("egress-ams"))
    );
    update_profile(
        &mut record,
        &changes(json!({ "join_key": "  tskey-new  " })),
        "",
    )
    .expect("changed");
    assert_eq!(
        secret(&record, "").expect("readable")["join_key"],
        "tskey-new"
    );
    assert_eq!(record["revision"], 4);
}

#[test]
fn script_directives_of_an_openvpn_config_are_dropped() {
    crate::logging::captured::start();
    let text = "client\nremote a.b 1194\nup /tmp/x.sh\nplugin foo.so\nscript-security 2\nroute-up 'sh -c id'\ncipher AES-256-GCM\n<ca>\nx\n</ca>\n";
    let groups = parse_bundle("hooks.ovpn", text.as_bytes()).expect("parsed");
    assert!(
        !crate::logging::captured::containing("dropped up, plugin, script-security, route-up")
            .is_empty()
    );
    assert_eq!(
        groups[0].template,
        "client\ncipher AES-256-GCM\n<ca>\nx\n</ca>\n"
    );
}

fn plain(host: &str, port: i64) -> Endpoint {
    Endpoint {
        host: host.into(),
        port,
        proto: "udp".into(),
        public_key: String::new(),
        preshared_key: String::new(),
        allowed_ips: "0.0.0.0/0".into(),
        label: "l".into(),
    }
}

#[test]
fn an_endpoint_the_model_refuses_is_worded_as_pydantic_words_it() {
    assert_eq!(
        endpoint_model("a", &plain("h", 99_999), None),
        Err(Refused("1 validation error for VpnEndpoint\nport\n  Input should be less than or equal to 65535 [type=less_than_equal, input_value=99999, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.14/v/less_than_equal".into()))
    );
    assert_eq!(
        endpoint_model("a", &plain(&"x".repeat(254), 1), None),
        Err(Refused("1 validation error for VpnEndpoint\nhost\n  String should have at most 253 characters [type=string_too_long, input_value='xxxxxxxxxxxxxxxxxxxxxxxx...xxxxxxxxxxxxxxxxxxxxxxx', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.14/v/string_too_long".into()))
    );
}

#[test]
fn an_archive_is_told_by_its_end_record_and_one_python_cannot_read_is_no_refusal() {
    let config = "client\nremote a.b 1194\n<ca>\nx\n</ca>\n";
    let mut archive = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    let packed =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    archive.start_file("a.ovpn", packed).expect("a member");
    archive.write_all(config.as_bytes()).expect("written");
    let packed_archive = archive.finish().expect("an archive").into_inner();
    assert!(is_zipfile(&packed_archive) && !is_zipfile(config.as_bytes()));
    assert_eq!(
        parse_bundle("a.zip", &packed_archive).expect("parsed")[0].endpoints[0].host,
        "a.b"
    );
    let mut cut = packed_archive;
    let middle = cut.len() / 3;
    cut[middle..middle + 8].fill(0);
    assert!(matches!(
        parse_bundle("a.zip", &cut),
        Err(EditRefused::Broken(_))
    ));
}

fn allowed(vpn: bool) -> Map<String, Value> {
    changes(json!({ "vpn": vpn }))
}

#[test]
fn users_are_offered_the_profiles_open_to_them_and_the_endpoints_published() {
    let mut kept = Map::new();
    let asked = Import {
        name: "Nord".into(),
        username: "u".into(),
        password: "p".into(),
        users: vec!["bob".into()],
        groups: vec!["staff".into()],
        kind: None,
    };
    let mut record = import_profiles(
        &mut kept,
        &asked,
        "ovpn.zip",
        &nord(&["us1", "de1", "fr1"]),
        "",
    )
    .expect("imported")
    .remove(0);
    let ids: Vec<Value> = endpoints(&record).iter().map(|e| e["id"].clone()).collect();
    assert_eq!(ids.len(), 6);
    let names =
        |kept: &Map<String, Value>, user: &str, groups: &[String], vpn: bool| -> Vec<Value> {
            choices_for(kept, user, groups, &allowed(vpn))
                .iter()
                .map(|c| c["name"].clone())
                .collect()
        };
    assert!(names(&kept, "alice", &[], true).is_empty());
    assert_eq!(names(&kept, "bob", &[], true), [json!("Nord")]);
    assert_eq!(
        names(&kept, "carol", &["staff".into()], true),
        [json!("Nord")]
    );
    // Nothing published offers the first endpoint alone; publishing orders the offer.
    let offered = |kept: &Map<String, Value>| -> Vec<Value> {
        choices_for(kept, "bob", &[], &allowed(true))[0]["endpoints"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|e| e["id"].clone())
            .collect()
    };
    assert_eq!(offered(&kept), ids[..1]);
    update_profile(
        &mut record,
        &changes(json!({ "published": [ids[2], ids[0]] })),
        "",
    )
    .expect("changed");
    kept.insert(
        record["id"].as_str().expect("an id").into(),
        Value::Object(record.clone()),
    );
    assert_eq!(offered(&kept), [ids[2].clone(), ids[0].clone()]);
    assert!(names(&kept, "bob", &[], false).is_empty());
}

#[test]
fn choose_resolves_a_launch_to_a_profile_and_an_endpoint() {
    let mut kept = Map::new();
    let asked = Import {
        name: "Nord".into(),
        username: "u".into(),
        password: "p".into(),
        users: vec!["bob".into()],
        groups: Vec::new(),
        kind: None,
    };
    let mut record = import_profiles(&mut kept, &asked, "ovpn.zip", &nord(&["us1", "de1"]), "")
        .expect("imported")
        .remove(0);
    let id = record["id"].as_str().expect("an id").to_owned();
    let ids: Vec<String> = endpoints(&record)
        .iter()
        .map(|e| id_of(e).to_owned())
        .collect();
    let bob = Some(("bob", false, [].as_slice()));
    let chosen = choose(&kept, &id, None, bob, &allowed(true), "").expect("chosen");
    assert_eq!(id_of(&chosen.1), ids[0]);
    update_profile(&mut record, &changes(json!({ "published": [ids[1]] })), "").expect("changed");
    kept.insert(id.clone(), Value::Object(record));
    assert_eq!(
        choose(&kept, &id, Some(&ids[0]), bob, &allowed(true), "").map(|_| ()),
        Err((404, "That VPN endpoint is not offered."))
    );
    assert_eq!(
        choose(
            &kept,
            &id,
            None,
            Some(("alice", false, [].as_slice())),
            &allowed(true),
            ""
        )
        .map(|_| ()),
        Err((403, "That VPN profile is not open to this account."))
    );
    assert_eq!(
        choose(&kept, &id, None, bob, &allowed(false), "").map(|_| ()),
        Err((403, "VPNs are not open to this account."))
    );
    assert_eq!(
        choose(&kept, "gone", None, bob, &allowed(true), "").map(|_| ()),
        Err((404, "That VPN profile is gone."))
    );
    let admin = choose(
        &kept,
        &id,
        None,
        Some(("admin", true, [].as_slice())),
        &allowed(true),
        "",
    )
    .expect("chosen");
    assert_eq!(id_of(&admin.1), ids[1]);
    assert_eq!(
        choose(&kept, &id, None, bob, &allowed(true), "a-store-key").map(|_| ()),
        Ok(()),
        "kept in the clear, read without a key"
    );
}

#[test]
fn archives_python_cannot_read_or_that_hold_nothing_are_answered_as_python_answers_them() {
    use base64::Engine as _;
    // Python's deflated archive with eight bytes zeroed: zipfile raises BadZipFile (Bad CRC-32).
    let cut = base64::engine::general_purpose::STANDARD
        .decode("UEsDBBQAAAAIAPe5j10V6zTCKwAAANACAAAGAAAAYS5vdnBuS87JTM0r4SpKzc0vSVVIAAAAAAAAAACySU6046rgstEH0cmjakbVDBE1AFBLAQIUAxQAAAAIAPe5j10V6zTCKwAAANACAAAGAAAAAAAAAAAAAACAAQAAAABhLm92cG5QSwUGAAAAAAEAAQA0AAAATwAAAAAA")
        .expect("base64");
    assert!(matches!(
        parse_bundle("a.zip", &cut),
        Err(EditRefused::Broken(_))
    ));
    // A config that ends in an empty end record is an empty archive to Python's zipfile.
    let mut fake = b"client\nremote a.b 1194\n<ca>\nx\n</ca>\n".to_vec();
    fake.extend(b"PK\x05\x06");
    fake.extend([0u8; 18]);
    assert_eq!(
        parse_bundle("a.ovpn", &fake).map(|_| ()),
        Err(EditRefused::Refused(Refused(
            "Nothing in the upload is an OpenVPN (.ovpn) or WireGuard (.conf) config.".into()
        )))
    );
}

#[test]
fn a_bzip2_archive_is_read_as_zipfile_reads_it() {
    use base64::Engine as _;
    let cases: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/vpn/bundles.json")).expect("JSON");
    for case in cases.as_array().expect("cases") {
        let archive = base64::engine::general_purpose::STANDARD
            .decode(case["archive"].as_str().expect("an archive"))
            .expect("base64");
        let ours = parse_bundle("a.zip", &archive).map(|parsed| {
            parsed
                .iter()
                .map(|group| {
                    json!({
                        "kind": group.kind,
                        "template": group.template,
                        "endpoints": group.endpoints.iter().map(|endpoint| json!({
                            "host": endpoint.host, "port": endpoint.port, "proto": endpoint.proto,
                            "public_key": endpoint.public_key, "preshared_key": endpoint.preshared_key,
                            "allowed_ips": endpoint.allowed_ips, "label": endpoint.label,
                        })).collect::<Vec<_>>(),
                        "files": group.files,
                    })
                })
                .collect::<Vec<_>>()
        });
        match (ours, case.get("parsed")) {
            (Ok(ours), Some(python)) => assert_eq!(&json!(ours), python, "{}", case["name"]),
            (Err(EditRefused::Broken(why)), None) => {
                assert_eq!(
                    Some(why.as_str()),
                    case["message"].as_str(),
                    "{}",
                    case["name"]
                );
            }
            (ours, python) => panic!(
                "{}: here {:?}, python {python:?}",
                case["name"],
                ours.map(|_| ())
            ),
        }
    }
}

fn rendered_env(record: &Map<String, Value>, addresses: &[&str]) -> String {
    let endpoint = record["endpoints"][0]
        .as_object()
        .cloned()
        .expect("an endpoint");
    let addresses: Vec<String> = addresses
        .iter()
        .map(|address| (*address).to_owned())
        .collect();
    render::render(record, &endpoint, "10.230.8.2", &addresses, "node-a", "")
        .expect("rendered")["env"]
        .clone()
}

#[test]
fn direct_egress_is_told_the_nodes_own_addresses_to_hold_the_sessions_off() {
    let mut kept = Map::new();
    let record = import_mesh(
        &mut kept,
        &mesh("Tailnet", "https://plane.example.com", "k", "direct", ""),
        "",
    )
    .expect("made");
    assert!(
        rendered_env(&record, &["198.51.100.7", "10.52.3.146"])
            .contains("NODE_ADDRESSES=198.51.100.7,10.52.3.146\n")
    );
    // Nothing that is no IPv4 address is passed on: the rules that hold them read `ip daddr`.
    assert!(
        rendered_env(
            &record,
            &[
                "198.51.100.7",
                "",
                "node.example.com",
                "fd00::1",
                "198.51.100.7"
            ]
        )
        .contains("NODE_ADDRESSES=198.51.100.7\n")
    );
    assert!(rendered_env(&record, &[]).contains("NODE_ADDRESSES=''\n"));
}

#[test]
fn a_mesh_profile_leaves_by_this_node_unless_it_was_told_otherwise() {
    let mut kept = Map::new();
    let mut made = |name: &str, egress: &str, exit_node: &str| {
        import_mesh(
            &mut kept,
            &mesh(name, "https://plane.example.com", "k", egress, exit_node),
            "",
        )
        .expect("made")
    };
    let plain = made("Tailnet", "direct", "");
    let held = made("Mesh only", "mesh", "");
    let out = made("By the exit", "exit", "egress-fra");
    assert!(rendered_env(&plain, &[]).contains("MESH_EGRESS=direct\n"));
    assert!(rendered_env(&held, &[]).contains("MESH_EGRESS=mesh\n"));
    let env = rendered_env(&out, &[]);
    assert!(env.contains("MESH_EGRESS=exit\n") && env.contains("MESH_EXIT_NODE=egress-fra\n"));
    let shown = |record: &Map<String, Value>| view(record, Vec::new(), "");
    assert_eq!(
        (
            shown(&plain)["mesh_egress"].clone(),
            shown(&held)["mesh_egress"].clone()
        ),
        (json!("direct"), json!("mesh"))
    );
    assert_eq!(
        (
            shown(&out)["mesh_egress"].clone(),
            shown(&out)["mesh_exit_node"].clone()
        ),
        (json!("exit"), json!("egress-fra"))
    );
}

#[test]
fn how_a_mesh_profiles_sessions_leave_is_changed_by_an_edit() {
    let mut kept = Map::new();
    let mut record = import_mesh(
        &mut kept,
        &mesh("Tailnet", "https://plane.example.com", "k", "direct", ""),
        "",
    )
    .expect("made");
    update_profile(
        &mut record,
        &changes(json!({ "egress": "exit", "exit_node": "  egress-ams  " })),
        "",
    )
    .expect("changed");
    assert_eq!(
        (
            record["mesh_egress"].clone(),
            record["mesh_exit_node"].clone()
        ),
        (json!("exit"), json!("egress-ams"))
    );
    // The peer stays named for a later edit, and the sessions stop leaving by it all the same.
    update_profile(&mut record, &changes(json!({ "egress": "mesh" })), "").expect("changed");
    let env = rendered_env(&record, &[]);
    assert!(env.contains("MESH_EGRESS=mesh\n") && env.contains("MESH_EXIT_NODE=egress-ams\n"));
}
