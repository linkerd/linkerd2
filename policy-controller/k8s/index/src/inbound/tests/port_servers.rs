use super::*;
use anyhow::Result;
use k8s::external_workload::{ExternalWorkload, ExternalWorkloadSpec, MeshTls};
use tokio::sync::watch;

/// A workload kind whose port lookups share the default port mechanism.
#[derive(Clone, Copy)]
enum Workload {
    /// Pod `pod-0` in `ns-0`.
    Pod,
    /// External workload `ew-0` in `ns-0`.
    External,
}

/// Every workload kind, so each test covers both lookup paths.
const WORKLOADS: [Workload; 2] = [Workload::Pod, Workload::External];

impl Workload {
    /// Applies the workload in `ns-0`, labeled `app=app-0`, with no ports.
    fn apply(self, test: &TestConfig) {
        match self {
            Self::Pod => {
                let mut pod = mk_pod("ns-0", "pod-0", Some(("container-0", None)));
                pod.labels_mut()
                    .insert("app".to_string(), "app-0".to_string());
                test.index.write().apply(pod);
            }
            Self::External => {
                let mut workload = ExternalWorkload::new(
                    "ew-0",
                    ExternalWorkloadSpec {
                        mesh_tls: MeshTls {
                            identity: "web.ns-0.serviceaccount.identity.linkerd.cluster.local"
                                .to_string(),
                            server_name: "web.ns-0.cluster.local".to_string(),
                        },
                        ports: None,
                        workload_ips: None,
                    },
                );
                workload.metadata.namespace = Some("ns-0".to_string());
                workload
                    .labels_mut()
                    .insert("app".to_string(), "app-0".to_string());
                test.index.write().apply(workload);
            }
        }
    }

    /// Looks up the workload's server receiver for `port`.
    fn lookup(self, test: &TestConfig, port: u16) -> Result<watch::Receiver<InboundServer>> {
        let port = port.try_into().unwrap();
        match self {
            Self::Pod => test.index.write().pod_server_rx("ns-0", "pod-0", port),
            Self::External => test
                .index
                .write()
                .external_workload_server_rx("ns-0", "ew-0", port),
        }
    }

    /// Applies a `Server` named `name` that selects the workload on `port`.
    fn apply_server(self, test: &TestConfig, name: &str, port: u16) {
        let mut server = mk_server(
            "ns-0",
            name,
            Port::Number(port.try_into().unwrap()),
            None,
            Some(("app", "app-0")),
            Some(k8s::policy::server::ProxyProtocol::Http1),
        );
        if let Self::External = self {
            server.spec.selector = k8s::policy::server::Selector::ExternalWorkload(
                Some(("app", "app-0")).into_iter().collect(),
            );
        }
        test.index.write().apply(server);
    }

    /// Holds a default receiver on each of `count` distinct ports.
    fn hold_defaults(self, test: &TestConfig, count: usize) -> Vec<watch::Receiver<InboundServer>> {
        (0..count)
            .map(|i| {
                self.lookup(test, 1000 + u16::try_from(i).unwrap())
                    .expect("ports within the limit should resolve")
            })
            .collect()
    }
}

/// Default ports with no receiver are reclaimed before the limit is checked.
///
/// Drops a receiver on each of `max` ports, then looks up a new port, which catches a missing reclaim.
#[test]
fn idle_default_ports_are_reclaimed() {
    for workload in WORKLOADS {
        // Index one workload under a limit of two default ports.
        let max = NonZeroUsize::new(2).unwrap();
        let test = TestConfig::with_max_default_ports(max);
        workload.apply(&test);

        // Each receiver is dropped at once.
        for i in 0..max.get() {
            drop(
                workload
                    .lookup(&test, 1000 + u16::try_from(i).unwrap())
                    .unwrap(),
            );
        }

        // A new port past the limit resolves only if the idle ports are reclaimed first.
        let rx = workload
            .lookup(&test, 4000)
            .expect("idle ports should be reclaimed");
        assert_eq!(*rx.borrow(), test.default_server());
    }
}

/// Held default ports count toward the limit until their receiver drops.
///
/// Holds `max` ports, which catches an ignored limit, a refused hit, or no slot freed on drop.
#[test]
fn held_default_ports_count_toward_the_limit() {
    for workload in WORKLOADS {
        // Index one workload under a limit of two default ports.
        let max = NonZeroUsize::new(2).unwrap();
        let test = TestConfig::with_max_default_ports(max);
        workload.apply(&test);
        // Hold a receiver on each of `max` ports so every entry counts.
        let mut held = workload.hold_defaults(&test, max.get());

        // A new port is refused while held receivers fill the limit.
        assert!(workload.lookup(&test, 4000).is_err());

        // A port already indexed still resolves at the limit.
        let rx = workload
            .lookup(&test, 1000)
            .expect("indexed port should resolve at the limit");
        assert_eq!(*rx.borrow(), test.default_server());
        drop(rx);

        // Dropping one held receiver frees a slot.
        drop(held.pop());
        let rx = workload
            .lookup(&test, 4000)
            .expect("a freed slot should admit a new port");
        assert_eq!(*rx.borrow(), test.default_server());
    }
}

/// Ports selected by a `Server` resolve at the limit and do not count toward it.
///
/// Holds `max` ports and selects port 9 by `Server`, which catches `Server` entries counted toward the limit.
#[test]
fn server_ports_are_exempt_from_the_limit() {
    for workload in WORKLOADS {
        // Index one workload under a limit of two default ports.
        let max = NonZeroUsize::new(2).unwrap();
        let test = TestConfig::with_max_default_ports(max);
        workload.apply(&test);
        // Hold a receiver on each of `max` ports so every entry counts.
        let mut held = workload.hold_defaults(&test, max.get());

        // A `Server` port resolves even though the defaults fill the limit.
        workload.apply_server(&test, "srv-9", 9);
        let rx = workload
            .lookup(&test, 9)
            .expect("server port should resolve at the limit");
        assert_eq!(
            rx.borrow().reference,
            ServerRef::Server("srv-9".to_string()),
        );
        drop(rx);

        // The held defaults alone fill the limit.
        assert!(workload.lookup(&test, 4000).is_err());

        // One freed default admits a new port while the `Server` entry stays.
        drop(held.pop());
        let rx = workload
            .lookup(&test, 4000)
            .expect("a freed slot should admit a new port");
        assert_eq!(*rx.borrow(), test.default_server());
    }
}

/// Ports selected by a `Server` stay indexed with no receiver.
///
/// Selects 8080 unwatched and reclaims via `max + 1` other ports, which catches `Server` entries reclaimed with idle defaults.
#[test]
fn server_ports_outlive_their_receivers() {
    for workload in WORKLOADS {
        // Index one workload under a limit of two default ports.
        let max = NonZeroUsize::new(2).unwrap();
        let test = TestConfig::with_max_default_ports(max);
        workload.apply(&test);
        // Select 8080 by `Server` and never hold its receiver.
        workload.apply_server(&test, "srv-8080", 8080);

        // Each receiver is dropped at once so every lookup reclaims.
        for i in 0..=max.get() {
            drop(
                workload
                    .lookup(&test, 1000 + u16::try_from(i).unwrap())
                    .unwrap(),
            );
        }

        // The `Server` entry survives every reclaim.
        let rx = workload.lookup(&test, 8080).unwrap();
        assert_eq!(
            rx.borrow().reference,
            ServerRef::Server("srv-8080".to_string()),
        );
    }
}

/// A held default port stays indexed and receives a later `Server`.
///
/// Holds 8080 across a reclaim and then selects it, which catches a watched default reclaimed.
#[test]
fn held_default_port_receives_a_later_server() {
    for workload in WORKLOADS {
        // Index one workload under a limit of two default ports.
        let max = NonZeroUsize::new(2).unwrap();
        let test = TestConfig::with_max_default_ports(max);
        workload.apply(&test);

        // Hold the default receiver for 8080 across the reclaim.
        let mut rx = workload.lookup(&test, 8080).unwrap();
        assert_eq!(*rx.borrow_and_update(), test.default_server());

        // A lookup on a new port reclaims.
        drop(workload.lookup(&test, 9000).unwrap());

        // The receiver sees the `Server` only if its entry was kept.
        workload.apply_server(&test, "srv-8080", 8080);
        assert!(rx.has_changed().unwrap());
        assert_eq!(
            rx.borrow_and_update().reference,
            ServerRef::Server("srv-8080".to_string()),
        );
    }
}

/// A reclaimed pod default is recreated with the pod's probe routes.
///
/// Probes 8080, reclaims it and looks it up again, which catches a lost probe route.
#[test]
fn reclaimed_default_keeps_probe_routes() {
    // Probe routes are only synthesized when probe networks are configured.
    let test = TestConfig::from_default_policy_with_probes(
        DefaultPolicy::Allow {
            authenticated_only: false,
            cluster_only: true,
        },
        vec!["10.0.0.0/8".parse().unwrap()],
    );

    // Apply a pod with a liveness probe on 8080.
    let mut pod = mk_pod_with_containers(
        "ns-0",
        "pod-0",
        Some(Container {
            name: "container-0".to_string(),
            liveness_probe: Some(k8s::api::core::v1::Probe {
                http_get: Some(k8s::api::core::v1::HTTPGetAction {
                    path: Some("/live".to_string()),
                    port: k8s::IntOrString::Int(8080),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }),
    );
    pod.labels_mut()
        .insert("app".to_string(), "app-0".to_string());
    test.index.write().apply(pod);

    // The first receiver is dropped at once.
    let first = Workload::Pod.lookup(&test, 8080).unwrap().borrow().clone();

    // A lookup on another port reclaims 8080.
    drop(Workload::Pod.lookup(&test, 9000).unwrap());

    // The recreated default keeps the probe route.
    let second = Workload::Pod.lookup(&test, 8080).unwrap().borrow().clone();
    assert_eq!(first, second);
    assert_ne!(first, test.default_server(), "probe route is missing");
}
