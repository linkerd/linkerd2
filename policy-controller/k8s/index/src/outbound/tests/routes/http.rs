use kube::Resource;
use linkerd_policy_controller_core::{
    outbound::{Backend, Kind, ResourceTarget, WeightedEgressNetwork, WeightedService},
    routes::GroupKindNamespaceName,
    POLICY_CONTROLLER_NAME,
};
use linkerd_policy_controller_k8s_api::gateway;
use tracing::Level;

use super::super::*;

#[test]
fn backend_service() {
    tracing_subscriber::fmt()
        .with_max_level(Level::TRACE)
        .try_init()
        .ok();

    let test = TestConfig::default();

    // Create apex service.
    let apex = mk_service("ns", "apex", 8080);
    test.index.write().apply(apex);

    // Create httproute.
    let route = mk_route(
        "ns",
        "route",
        8080,
        "apex",
        "backend",
        super::BackendKind::Service,
    );
    test.index.write().apply(route);

    let mut rx = test
        .index
        .write()
        .outbound_policy_rx(ResourceTarget {
            name: "apex".to_string(),
            namespace: "ns".to_string(),
            port: 8080.try_into().unwrap(),
            source_namespace: "ns".to_string(),
            kind: Kind::Service,
        })
        .expect("apex.ns should exist");

    {
        let policy = rx.borrow_and_update();
        let backend = policy
            .http_routes
            .get(&GroupKindNamespaceName {
                group: k8s::policy::HttpRoute::group(&()),
                kind: k8s::policy::HttpRoute::kind(&()),
                namespace: "ns".into(),
                name: "route".into(),
            })
            .expect("route should exist")
            .rules
            .first()
            .expect("rule should exist")
            .backends
            .first()
            .expect("backend should exist");

        let exists = match backend {
            Backend::Invalid { .. } => &false,
            Backend::Service(WeightedService { exists, .. }) => exists,
            _ => panic!("backend should be a service, but got {backend:?}"),
        };

        // Backend should not exist.
        assert!(!exists);
    }

    // Create backend service.
    let backend = mk_service("ns", "backend", 8080);
    test.index.write().apply(backend);
    assert!(rx.has_changed().unwrap());

    {
        let policy = rx.borrow_and_update();
        let backend = policy
            .http_routes
            .get(&GroupKindNamespaceName {
                group: k8s::policy::HttpRoute::group(&()),
                kind: k8s::policy::HttpRoute::kind(&()),
                namespace: "ns".into(),
                name: "route".into(),
            })
            .expect("route should exist")
            .rules
            .first()
            .expect("rule should exist")
            .backends
            .first()
            .expect("backend should exist");

        let exists = match backend {
            Backend::Service(WeightedService { exists, .. }) => exists,
            backend => panic!("backend should be a service, but got {backend:?}"),
        };

        // Backend should exist.
        assert!(exists);
    }
}

#[test]
fn route_conversion_error_logged_only_in_parent_namespace() {
    let test = TestConfig::default();

    // Each namespace with a Service has its own namespace index.
    for ns in ["ns-1", "ns-2", "ns-3"] {
        test.index.write().apply(mk_service(ns, "apex", 8080));
    }

    // An invalid timeout annotation makes the conversion fail.
    let mut route = mk_route(
        "ns-1",
        "route",
        8080,
        "apex",
        "apex",
        super::BackendKind::Service,
    );
    route.metadata.annotations = Some(
        [(
            "timeout.linkerd.io/request".to_string(),
            "bogus".to_string(),
        )]
        .into(),
    );

    // Only the namespace index of the Service parent converts the route.
    let warnings = conversion_warnings(|| test.index.write().apply(route.clone()));
    assert_eq!(warnings, 1);

    // No namespace index converts a route whose only parent is a Gateway.
    route.spec.parent_refs = Some(vec![gateway::HttpRouteParentRefs {
        group: Some("gateway.networking.k8s.io".to_string()),
        kind: Some("Gateway".to_string()),
        namespace: None,
        name: "gateway".to_string(),
        section_name: None,
        port: None,
    }]);
    route.status = None;
    let warnings = conversion_warnings(|| test.index.write().apply(route));
    assert_eq!(warnings, 0);
}

#[test]
fn backend_egress_network() {
    tracing_subscriber::fmt()
        .with_max_level(Level::TRACE)
        .try_init()
        .ok();

    let test = TestConfig::default();

    // Create apex service.
    let apex = mk_egress_network("ns", "apex");
    test.index.write().apply(apex);

    // Create httproute.
    let route = mk_route(
        "ns",
        "route",
        8080,
        "apex",
        "apex",
        super::BackendKind::Egress,
    );
    test.index.write().apply(route);

    let mut rx = test
        .index
        .write()
        .outbound_policy_rx(ResourceTarget {
            name: "apex".to_string(),
            namespace: "ns".to_string(),
            port: 8080.try_into().unwrap(),
            source_namespace: "ns".to_string(),
            kind: Kind::EgressNetwork("192.168.0.1:8080".parse().unwrap()),
        })
        .expect("apex.ns should exist");

    {
        let policy = rx.borrow_and_update();
        let backend = policy
            .http_routes
            .get(&GroupKindNamespaceName {
                group: k8s::policy::HttpRoute::group(&()),
                kind: k8s::policy::HttpRoute::kind(&()),
                namespace: "ns".into(),
                name: "route".into(),
            })
            .expect("route should exist")
            .rules
            .first()
            .expect("rule should exist")
            .backends
            .first()
            .expect("backend should exist");

        let exists = match backend {
            Backend::Invalid { .. } => &false,
            Backend::EgressNetwork(WeightedEgressNetwork { exists, .. }) => exists,
            _ => panic!("backend should be an egress network, but got {backend:?}"),
        };

        // Backend should exist.
        assert!(exists);
    }
}

fn mk_route(
    ns: impl ToString,
    name: impl ToString,
    port: u16,
    parent: impl ToString,
    backend_name: impl ToString,
    backend: super::BackendKind,
) -> k8s::policy::HttpRoute {
    use k8s::{policy::httproute::*, Time};
    let (group, kind) = match backend {
        super::BackendKind::Service => ("core".to_string(), "Service".to_string()),
        super::BackendKind::Egress => {
            ("policy.linkerd.io".to_string(), "EgressNetwork".to_string())
        }
    };

    HttpRoute {
        metadata: k8s::ObjectMeta {
            namespace: Some(ns.to_string()),
            name: Some(name.to_string()),
            creation_timestamp: Some(Time(Timestamp::now())),
            ..Default::default()
        },
        spec: HttpRouteSpec {
            parent_refs: Some(vec![gateway::HttpRouteParentRefs {
                group: Some(group.clone()),
                kind: Some(kind.clone()),
                namespace: Some(ns.to_string()),
                name: parent.to_string(),
                section_name: None,
                port: Some(port.into()),
            }]),
            hostnames: None,
            rules: Some(vec![HttpRouteRule {
                matches: Some(vec![gateway::HttpRouteRulesMatches {
                    path: Some(gateway::HttpRouteRulesMatchesPath {
                        value: Some("/foo/bar".to_string()),
                        r#type: Some(gateway::HttpRouteRulesMatchesPathType::Exact),
                    }),
                    headers: None,
                    query_params: None,
                    method: Some(gateway::HttpRouteRulesMatchesMethod::Get),
                }]),
                filters: None,
                backend_refs: Some(vec![gateway::HttpRouteRulesBackendRefs {
                    weight: None,
                    group: Some(group.clone()),
                    kind: Some(kind.clone()),
                    namespace: Some(ns.to_string()),
                    name: backend_name.to_string(),
                    port: Some(port.into()),
                    filters: None,
                }]),
                timeouts: None,
            }]),
        },
        status: Some(gateway::HttpRouteStatus {
            parents: vec![gateway::HttpRouteStatusParents {
                parent_ref: gateway::HttpRouteStatusParentsParentRef {
                    group: Some(group),
                    kind: Some(kind),
                    namespace: Some(ns.to_string()),
                    name: parent.to_string(),
                    section_name: None,
                    port: Some(port.into()),
                },
                controller_name: POLICY_CONTROLLER_NAME.to_string(),
                conditions: vec![k8s::Condition {
                    last_transition_time: Time(Timestamp::MIN),
                    message: "".to_string(),
                    observed_generation: None,
                    reason: "Accepted".to_string(),
                    status: "True".to_string(),
                    type_: "Accepted".to_string(),
                }],
            }],
        }),
    }
}

/// Counts the "Failed to convert route" warnings that `f` logs.
fn conversion_warnings(f: impl FnOnce()) -> usize {
    #[derive(Clone, Default)]
    struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Logs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    let logs = logs.0.lock().unwrap();
    String::from_utf8_lossy(&logs)
        .matches("Failed to convert route")
        .count()
}
