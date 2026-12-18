mod annotation;
mod authorization_policy;
mod grpc_routes;
mod http_routes;
mod meshtls_authentication;
mod network_authentication;
mod ratelimit_policy;
mod server_authorization;

use crate::{
    defaults::DefaultPolicy,
    inbound::index::{Index, SharedIndex},
    inbound::server_authorization::ServerSelector,
    ClusterInfo,
};
use ahash::AHashMap as HashMap;
use kubert::index::IndexNamespacedResource;
use linkerd_policy_controller_core::{
    inbound::{
        AuthorizationRef, ClientAuthentication, ClientAuthorization, GrpcRoute, HttpRoute,
        InboundServer, ProxyProtocol, RouteRef, ServerRef,
    },
    IdentityMatch, IpNet, Ipv4Net, Ipv6Net, NetworkMatch,
};
use linkerd_policy_controller_k8s_api::{
    self as k8s,
    api::core::v1::{Container, ContainerPort},
    policy::{server::Port, LocalTargetRef, NamespacedTargetRef},
    ResourceExt,
};
use maplit::*;
use std::sync::Arc;
use tokio::time;

#[test]
fn pod_must_exist_for_lookup() {
    let test = TestConfig::default();
    test.index
        .write()
        .pod_server_rx("ns-0", "pod-0", 8080.try_into().unwrap())
        .expect_err("pod-0.ns-0 must not exist");
}

#[test]
fn server_reset_preserves_watch_and_ignores_overlapping_removal() {
    let test = TestConfig::default();
    let mut pod = mk_pod("ns-0", "pod-0", Some(("container-0", None)));
    pod.labels_mut().insert("app".into(), "app-0".into());
    test.index.write().apply(pod);
    let mut rx = test
        .index
        .write()
        .pod_server_rx("ns-0", "pod-0", 8080.try_into().unwrap())
        .unwrap();

    let srv_old = mk_server(
        "ns-0",
        "srv-old",
        Port::Number(8080.try_into().unwrap()),
        Some(("app", "app-0")),
        None::<(&str, &str)>,
        Some(k8s::policy::server::ProxyProtocol::Http1),
    );
    let srv_new = mk_server(
        "ns-0",
        "srv-new",
        Port::Number(8080.try_into().unwrap()),
        Some(("app", "app-0")),
        None::<(&str, &str)>,
        Some(k8s::policy::server::ProxyProtocol::Grpc),
    );
    test.index.write().apply(srv_old.clone());
    assert_eq!(
        rx.borrow_and_update().reference,
        ServerRef::Server("srv-old".into())
    );

    // Overlapping key in both `added` and `removed`: removal takes precedence,
    // `srv-new` replaces `srv-old`, and the existing watch channel stays open.
    let removed = [(
        "ns-0".to_string(),
        ["srv-old".to_string()].into_iter().collect(),
    )]
    .into_iter()
    .collect();
    test.index
        .write()
        .reset(vec![srv_old, srv_new.clone()], removed);
    assert!(rx.has_changed().unwrap());
    let updated = rx.borrow_and_update().clone();
    assert_eq!(updated.reference, ServerRef::Server("srv-new".into()));
    assert_eq!(updated.protocol, ProxyProtocol::Grpc);

    // Removing the last server via overlapping reset returns the default server
    // without closing the watch.
    let removed = [(
        "ns-0".to_string(),
        ["srv-new".to_string()].into_iter().collect(),
    )]
    .into_iter()
    .collect();
    test.index.write().reset(vec![srv_new], removed);
    assert!(rx.has_changed().unwrap());
    assert_eq!(*rx.borrow_and_update(), test.default_server());
}

#[test]
fn http_route_reset_preserves_other_api_group() {
    let test = TestConfig::default();
    let mut pod = mk_pod("ns-0", "pod-0", Some(("container-0", None)));
    pod.labels_mut().insert("app".into(), "app-0".into());
    test.index.write().apply(pod);
    test.index.write().apply(mk_server(
        "ns-0",
        "srv-8080",
        Port::Number(8080.try_into().unwrap()),
        Some(("app", "app-0")),
        None::<(&str, &str)>,
        Some(k8s::policy::server::ProxyProtocol::Http1),
    ));
    let mut rx = test
        .index
        .write()
        .pod_server_rx("ns-0", "pod-0", 8080.try_into().unwrap())
        .unwrap();

    let accepted_status = |group: &str| k8s::gateway::HttpRouteStatus {
        parents: vec![k8s::gateway::HttpRouteStatusParents {
            parent_ref: k8s::gateway::HttpRouteStatusParentsParentRef {
                group: Some(group.into()),
                kind: Some("Server".into()),
                namespace: Some("ns-0".into()),
                name: "srv-8080".into(),
                section_name: None,
                port: None,
            },
            controller_name: linkerd_policy_controller_core::POLICY_CONTROLLER_NAME.into(),
            conditions: vec![k8s::Condition {
                last_transition_time: k8s::Time(jiff::Timestamp::MIN),
                message: "".into(),
                observed_generation: None,
                reason: "Accepted".into(),
                status: "True".into(),
                type_: "Accepted".into(),
            }],
        }],
    };
    let parent_ref = k8s::gateway::HttpRouteParentRefs {
        group: Some("policy.linkerd.io".into()),
        kind: Some("Server".into()),
        namespace: None,
        name: "srv-8080".into(),
        section_name: None,
        port: None,
    };

    let policy_route = k8s::policy::HttpRoute {
        metadata: k8s::ObjectMeta {
            namespace: Some("ns-0".into()),
            name: Some("policy-route".into()),
            ..Default::default()
        },
        spec: k8s::policy::HttpRouteSpec {
            parent_refs: Some(vec![parent_ref.clone()]),
            hostnames: None,
            rules: Some(vec![]),
        },
        status: Some(accepted_status("policy.linkerd.io")),
    };
    let gateway_route = k8s::gateway::HTTPRoute {
        metadata: k8s::ObjectMeta {
            namespace: Some("ns-0".into()),
            name: Some("gateway-route".into()),
            ..Default::default()
        },
        spec: k8s::gateway::HttpRouteSpec {
            parent_refs: Some(vec![parent_ref]),
            hostnames: None,
            rules: Some(vec![]),
            use_default_gateways: None,
        },
        status: Some(accepted_status("policy.linkerd.io")),
    };

    test.index.write().apply(policy_route);
    test.index.write().apply(gateway_route);
    assert_eq!(rx.borrow_and_update().http_routes.len(), 2);

    // Emptying policy::HttpRoute via reset must NOT wipe gateway::HTTPRoute.
    let removed = [(
        "ns-0".to_string(),
        ["policy-route".to_string()].into_iter().collect(),
    )]
    .into_iter()
    .collect();
    test.index
        .write()
        .reset(Vec::<k8s::policy::HttpRoute>::new(), removed);
    let routes = rx.borrow_and_update().http_routes.clone();
    assert_eq!(routes.len(), 1);
    assert!(routes.keys().any(|r| matches!(
        r,
        RouteRef::Resource(gkn) if gkn.name.as_ref() == "gateway-route"
    )));
}

struct TestConfig {
    index: SharedIndex,
    detect_timeout: time::Duration,
    default_policy: DefaultPolicy,
    cluster: ClusterInfo,
    _tracing: tracing::subscriber::DefaultGuard,
}

const DEFAULTS: [DefaultPolicy; 6] = [
    DefaultPolicy::Deny,
    DefaultPolicy::Allow {
        authenticated_only: true,
        cluster_only: false,
    },
    DefaultPolicy::Allow {
        authenticated_only: false,
        cluster_only: false,
    },
    DefaultPolicy::Allow {
        authenticated_only: true,
        cluster_only: true,
    },
    DefaultPolicy::Allow {
        authenticated_only: false,
        cluster_only: true,
    },
    DefaultPolicy::Audit,
];

fn mk_authorization_policy(
    ns: impl ToString,
    name: impl ToString,
    server: Option<impl ToString>,
    authns: impl IntoIterator<Item = NamespacedTargetRef>,
) -> k8s::policy::AuthorizationPolicy {
    k8s::policy::AuthorizationPolicy {
        metadata: k8s::ObjectMeta {
            namespace: Some(ns.to_string()),
            name: Some(name.to_string()),
            ..Default::default()
        },
        spec: k8s::policy::AuthorizationPolicySpec {
            target_ref: match server {
                Some(server) => LocalTargetRef {
                    group: Some("policy.linkerd.io".to_string()),
                    kind: "Server".to_string(),
                    name: server.to_string(),
                },
                None => LocalTargetRef {
                    group: Some("core".to_string()),
                    kind: "Namespace".to_string(),
                    name: ns.to_string(),
                },
            },
            required_authentication_refs: authns.into_iter().collect(),
        },
    }
}

fn mk_meshtls_authentication(
    ns: impl ToString,
    name: impl ToString,
    identities: impl IntoIterator<Item = String>,
    refs: impl IntoIterator<Item = NamespacedTargetRef>,
) -> k8s::policy::MeshTLSAuthentication {
    let identities = identities.into_iter().collect::<Vec<_>>();
    let identity_refs = refs.into_iter().collect::<Vec<_>>();
    k8s::policy::MeshTLSAuthentication {
        metadata: k8s::ObjectMeta {
            namespace: Some(ns.to_string()),
            name: Some(name.to_string()),
            ..Default::default()
        },
        spec: k8s::policy::MeshTLSAuthenticationSpec {
            identities: if identities.is_empty() {
                None
            } else {
                Some(identities)
            },
            identity_refs: if identity_refs.is_empty() {
                None
            } else {
                Some(identity_refs)
            },
        },
    }
}

fn mk_network_authentication(
    ns: impl ToString,
    name: impl ToString,
    networks: impl IntoIterator<Item = k8s::policy::network_authentication::Network>,
) -> k8s::policy::NetworkAuthentication {
    k8s::policy::NetworkAuthentication {
        metadata: k8s::ObjectMeta {
            namespace: Some(ns.to_string()),
            name: Some(name.to_string()),
            ..Default::default()
        },
        spec: k8s::policy::NetworkAuthenticationSpec {
            networks: networks.into_iter().collect(),
        },
    }
}

pub fn mk_pod_with_containers(
    ns: impl ToString,
    name: impl ToString,
    containers: impl IntoIterator<Item = Container>,
) -> k8s::Pod {
    k8s::Pod {
        metadata: k8s::ObjectMeta {
            namespace: Some(ns.to_string()),
            name: Some(name.to_string()),
            ..Default::default()
        },
        spec: Some(k8s::api::core::v1::PodSpec {
            containers: containers.into_iter().collect(),
            ..Default::default()
        }),
        ..k8s::Pod::default()
    }
}

fn mk_pod(
    ns: impl ToString,
    name: impl ToString,
    containers: impl IntoIterator<Item = (impl ToString, impl IntoIterator<Item = ContainerPort>)>,
) -> k8s::Pod {
    let containers = containers.into_iter().map(|(name, ports)| Container {
        name: name.to_string(),
        ports: Some(ports.into_iter().collect()),
        ..Default::default()
    });
    mk_pod_with_containers(ns, name, containers)
}

fn mk_server(
    ns: impl ToString,
    name: impl ToString,
    port: Port,
    srv_labels: impl IntoIterator<Item = (&'static str, &'static str)>,
    pod_labels: impl IntoIterator<Item = (&'static str, &'static str)>,
    proxy_protocol: Option<k8s::policy::server::ProxyProtocol>,
) -> k8s::policy::Server {
    k8s::policy::Server {
        metadata: k8s::ObjectMeta {
            namespace: Some(ns.to_string()),
            name: Some(name.to_string()),
            labels: Some(
                srv_labels
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            ),
            ..Default::default()
        },
        spec: k8s::policy::ServerSpec {
            port,
            selector: k8s::policy::server::Selector::Pod(pod_labels.into_iter().collect()),
            proxy_protocol,
            access_policy: None,
        },
    }
}

fn mk_default_policy(
    da: DefaultPolicy,
    cluster_nets: Vec<IpNet>,
) -> HashMap<AuthorizationRef, ClientAuthorization> {
    let all_nets = vec![Ipv4Net::default().into(), Ipv6Net::default().into()];

    let cluster_nets = cluster_nets.into_iter().map(NetworkMatch::from).collect();

    let authed = ClientAuthentication::TlsAuthenticated(vec![IdentityMatch::Suffix(vec![])]);

    match da {
        DefaultPolicy::Deny => None,
        DefaultPolicy::Allow {
            authenticated_only: true,
            cluster_only: false,
        } => Some((
            AuthorizationRef::Default("all-authenticated"),
            ClientAuthorization {
                authentication: authed,
                networks: all_nets,
            },
        )),
        DefaultPolicy::Allow {
            authenticated_only: false,
            cluster_only: false,
        } => Some((
            AuthorizationRef::Default("all-unauthenticated"),
            ClientAuthorization {
                authentication: ClientAuthentication::Unauthenticated,
                networks: all_nets,
            },
        )),
        DefaultPolicy::Allow {
            authenticated_only: true,
            cluster_only: true,
        } => Some((
            AuthorizationRef::Default("cluster-authenticated"),
            ClientAuthorization {
                authentication: authed,
                networks: cluster_nets,
            },
        )),
        DefaultPolicy::Allow {
            authenticated_only: false,
            cluster_only: true,
        } => Some((
            AuthorizationRef::Default("cluster-unauthenticated"),
            ClientAuthorization {
                authentication: ClientAuthentication::Unauthenticated,
                networks: cluster_nets,
            },
        )),
        DefaultPolicy::Audit => Some((
            AuthorizationRef::Default("audit"),
            ClientAuthorization {
                authentication: ClientAuthentication::Unauthenticated,
                networks: all_nets,
            },
        )),
    }
    .into_iter()
    .collect()
}

fn mk_default_http_routes() -> HashMap<RouteRef, HttpRoute> {
    Some((RouteRef::Default("default"), HttpRoute::default()))
        .into_iter()
        .collect()
}

fn mk_default_grpc_routes() -> HashMap<RouteRef, GrpcRoute> {
    Some((RouteRef::Default("default"), GrpcRoute::default()))
        .into_iter()
        .collect()
}

impl TestConfig {
    fn from_default_policy(default_policy: DefaultPolicy) -> Self {
        Self::from_default_policy_with_probes(default_policy, vec![])
    }

    fn from_default_policy_with_probes(
        default_policy: DefaultPolicy,
        probe_networks: Vec<IpNet>,
    ) -> Self {
        let _tracing = Self::init_tracing();
        let cluster_net = "192.0.2.0/24".parse().unwrap();
        let detect_timeout = time::Duration::from_secs(1);
        let cluster = ClusterInfo {
            networks: vec![cluster_net],
            control_plane_ns: "linkerd".to_string(),
            identity_domain: "cluster.example.com".into(),
            dns_domain: "cluster.example.com".into(),
            default_policy,
            default_detect_timeout: detect_timeout,
            default_opaque_ports: Default::default(),
            probe_networks,
            global_egress_network_namespace: Arc::new("linkerd-egress".to_string()),
        };
        let index = Index::shared(cluster.clone());
        Self {
            index,
            cluster,
            detect_timeout,
            default_policy,
            _tracing,
        }
    }

    fn default_server(&self) -> InboundServer {
        InboundServer {
            reference: ServerRef::Default(self.default_policy.as_str()),
            authorizations: mk_default_policy(self.default_policy, self.cluster.networks.clone()),
            ratelimit: None,
            protocol: ProxyProtocol::Detect {
                timeout: self.detect_timeout,
            },
            http_routes: mk_default_http_routes(),
            grpc_routes: Default::default(),
        }
    }

    fn init_tracing() -> tracing::subscriber::DefaultGuard {
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_test_writer()
                .with_max_level(tracing::Level::TRACE)
                .finish(),
        )
    }
}

impl Default for TestConfig {
    fn default() -> TestConfig {
        Self::from_default_policy(DefaultPolicy::Allow {
            authenticated_only: false,
            cluster_only: true,
        })
    }
}
