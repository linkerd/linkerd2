use super::{default_cluster_networks, make_server, TLS_ROUTE_API_VERSION};
use crate::{
    index::{SharedIndex, Update},
    Index, IndexMetrics,
};
use kubert::index::{IndexNamespacedResource, NamespacedRemoved};
use linkerd_policy_controller_k8s_api::{
    self as k8s_core_api, gateway, policy as linkerd_k8s_api, Resource,
};
use serde::de::DeserializeOwned;
use std::{collections::HashSet, sync::Arc};
use tokio::sync::{mpsc, watch};

fn make_index() -> (SharedIndex, mpsc::Receiver<Update>) {
    let (_, claims) = watch::channel(Arc::new(kubert::lease::Claim {
        holder: "test".to_string(),
        expiry: jiff::Timestamp::MAX,
    }));
    let (tx, rx) = mpsc::channel(100);
    let index = Index::shared(
        "test",
        claims,
        tx,
        IndexMetrics::register(&mut Default::default()),
        default_cluster_networks(),
        TLS_ROUTE_API_VERSION,
    );
    (index, rx)
}

fn make_service(namespace: &str, name: &str) -> k8s_core_api::Service {
    k8s_core_api::Service {
        metadata: k8s_core_api::ObjectMeta {
            namespace: Some(namespace.to_string()),
            name: Some(name.to_string()),
            ..Default::default()
        },
        spec: Some(k8s_core_api::ServiceSpec {
            cluster_ip: Some("10.96.0.10".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn make_route<R: DeserializeOwned + Resource<DynamicType = ()>>(name: &str, server: &str) -> R {
    serde_json::from_value(serde_json::json!({
        "apiVersion": R::api_version(&()),
        "kind": R::kind(&()),
        "metadata": { "namespace": "ns", "name": name },
        "spec": {
            "parentRefs": [{"group": "policy.linkerd.io", "kind": "Server", "name": server}],
            "hostnames": [],
            "rules": [],
        },
    }))
    .unwrap()
}

fn make_observed_status<S: DeserializeOwned>(mut status: serde_json::Value) -> S {
    if let Some(parents) = status.get_mut("parents").and_then(|p| p.as_array_mut()) {
        for parent in parents {
            if let Some(conditions) = parent.get_mut("conditions").and_then(|c| c.as_array_mut()) {
                for condition in conditions {
                    if let Some(obj) = condition.as_object_mut() {
                        obj.entry("observedGeneration")
                            .or_insert(serde_json::Value::Null);
                        obj.insert(
                            "lastTransitionTime".to_string(),
                            serde_json::json!("1970-01-01T00:00:00Z"),
                        );
                    }
                }
            }
        }
    }
    serde_json::from_value(status).unwrap()
}

#[test]
fn reset_routes_reconciles_once() {
    check_route_reset::<linkerd_k8s_api::HttpRoute>();
    check_route_reset::<gateway::HTTPRoute>();
    check_route_reset::<gateway::GRPCRoute>();
    check_route_reset::<gateway::TLSRoute>();
    check_route_reset::<gateway::TCPRoute>();
}

fn check_route_reset<R>()
where
    R: Clone + DeserializeOwned + Resource<DynamicType = ()>,
    Index: IndexNamespacedResource<R>,
{
    let (index, mut updates) = make_index();
    <Index as IndexNamespacedResource<linkerd_k8s_api::Server>>::apply(
        &mut index.write(),
        make_server("ns", "server", 8080, [], [], None),
    );

    let routes = (0..5)
        .map(|i| make_route::<R>(&format!("route-{i}"), "server"))
        .collect::<Vec<_>>();
    index.write().reset(routes.clone(), Default::default());

    let mut patched = HashSet::new();
    while let Ok(update) = updates.try_recv() {
        assert!(
            patched.insert(update.id.gkn.name.to_string()),
            "duplicate patch for {} on single reset",
            update.id.gkn.name
        );
    }
    assert_eq!(patched.len(), routes.len(), "one patch per stale route");

    // Re-running reset with identical unobserved routes makes no state change
    // and therefore emits no patches.
    index.write().reset(routes, Default::default());
    assert!(updates.try_recv().is_err());
}

#[test]
fn reset_noop_does_not_reconcile_unrelated_routes() {
    let (index, mut updates) = make_index();
    let server = make_server("ns", "server", 8080, [], [], None);
    let service = make_service("ns", "svc");
    let mut http_route = make_route::<gateway::HTTPRoute>("http-route", "server");
    let grpc_route = make_route::<gateway::GRPCRoute>("pending-grpc", "server");

    index.write().apply(server.clone());
    index.write().apply(service.clone());
    index.write().apply(http_route.clone());
    // Leave `grpc_route` without observed status so any full reconcile would
    // enqueue a patch for it, while draining the initial patches.
    index.write().apply(grpc_route);
    while let Ok(update) = updates.try_recv() {
        if update.id.gkn.name.as_ref() == "http-route" {
            let k8s_core_api::Patch::Merge(patch) = update.patch else {
                panic!("expected merge patch");
            };
            http_route.status = Some(make_observed_status(patch["status"].clone()));
        }
    }
    index.write().apply(http_route.clone());
    while updates.try_recv().is_ok() {}

    index.write().reset(vec![http_route], Default::default());
    assert!(
        updates.try_recv().is_err(),
        "unchanged HTTPRoute reset should not trigger reconciliation"
    );

    index.write().reset(vec![service], Default::default());
    assert!(
        updates.try_recv().is_err(),
        "unchanged Service reset should not trigger reconciliation"
    );

    index.write().reset(vec![server], Default::default());
    assert!(
        updates.try_recv().is_err(),
        "unchanged Server reset should not trigger reconciliation"
    );
}

#[test]
fn reset_overlapping_key_skips_insert_and_removes() {
    let (index, mut updates) = make_index();
    let server = make_server("ns", "server", 8080, [], [], None);
    let http_route = make_route::<gateway::HTTPRoute>("http-route", "server");
    let grpc_route = make_route::<gateway::GRPCRoute>("grpc-route", "server");
    let removed_grpc: NamespacedRemoved = [(
        "ns".to_string(),
        ["grpc-route".to_string()].into_iter().collect(),
    )]
    .into_iter()
    .collect();

    index.write().apply(server);
    index.write().apply(http_route);
    while updates.try_recv().is_ok() {}

    // Overlapping key that is not currently indexed: no state change, no reconcile.
    index
        .write()
        .reset(vec![grpc_route.clone()], removed_grpc.clone());
    assert!(updates.try_recv().is_err());

    // Index grpc_route (conflicting with http_route), then remove it via an
    // overlapping reset: grpc_route is removed and http_route becomes Accepted.
    index.write().apply(grpc_route.clone());
    while updates.try_recv().is_ok() {}

    index.write().reset(vec![grpc_route], removed_grpc);
    let update = updates.try_recv().expect("http-route should be reconciled");
    assert_eq!(update.id.gkn.name.as_ref(), "http-route");
    let k8s_core_api::Patch::Merge(patch) = update.patch else {
        panic!("expected merge patch");
    };
    assert_eq!(
        patch["status"]["parents"][0]["conditions"][0]["status"],
        "True"
    );
    assert!(updates.try_recv().is_err());
}

#[test]
fn reset_service_valid_to_invalid_reconciles_route() {
    let (index, mut updates) = make_index();
    let mut service = make_service("ns", "svc");
    let mut route = make_route::<gateway::GRPCRoute>("svc-route", "unused");
    route.spec.parent_refs = Some(vec![gateway::GrpcRouteParentRefs {
        name: "svc".to_string(),
        namespace: Some("ns".to_string()),
        group: Some("".to_string()),
        kind: Some("Service".to_string()),
        port: None,
        section_name: None,
    }]);

    index.write().apply(service.clone());
    index.write().apply(route.clone());
    let update = updates.try_recv().expect("initial accepted patch");
    let k8s_core_api::Patch::Merge(patch) = update.patch else {
        panic!("expected merge patch");
    };
    assert_eq!(
        patch["status"]["parents"][0]["conditions"][0]["status"],
        "True"
    );
    route.status = Some(make_observed_status(patch["status"].clone()));
    index.write().apply(route);
    assert!(updates.try_recv().is_err());

    // Transition the same Service key from a valid ClusterIP to headless ("None").
    service.spec.as_mut().unwrap().cluster_ip = Some("None".to_string());
    index.write().reset(vec![service], Default::default());
    let update = updates
        .try_recv()
        .expect("service validity change should reconcile route");
    assert_eq!(update.id.gkn.name.as_ref(), "svc-route");
    let k8s_core_api::Patch::Merge(patch) = update.patch else {
        panic!("expected merge patch");
    };
    assert_eq!(
        patch["status"]["parents"][0]["conditions"][0]["status"],
        "False"
    );
    assert!(updates.try_recv().is_err());
}

#[test]
fn reset_nonleader_retains_routes_for_later_leadership() {
    let (claims, claim_rx) = watch::channel(Arc::new(kubert::lease::Claim {
        holder: "other".to_string(),
        expiry: jiff::Timestamp::MAX,
    }));
    let (tx, mut updates) = mpsc::channel(100);
    let index = Index::shared(
        "test",
        claim_rx,
        tx,
        IndexMetrics::register(&mut Default::default()),
        default_cluster_networks(),
        TLS_ROUTE_API_VERSION,
    );
    let routes = (0..5)
        .map(|i| make_route::<gateway::GRPCRoute>(&format!("route-{i}"), "server"))
        .collect::<Vec<_>>();
    index.write().reset(routes, Default::default());
    assert!(updates.try_recv().is_err());

    claims
        .send(Arc::new(kubert::lease::Claim {
            holder: "test".to_string(),
            expiry: jiff::Timestamp::MAX,
        }))
        .unwrap();
    <Index as IndexNamespacedResource<linkerd_k8s_api::Server>>::apply(
        &mut index.write(),
        make_server("ns", "server", 8080, [], [], None),
    );
    let mut patched = HashSet::new();
    while let Ok(update) = updates.try_recv() {
        assert!(patched.insert(update.id.gkn.name.to_string()));
    }
    assert_eq!(patched.len(), 5);
}

#[test]
fn reset_ratelimits_and_egress_networks_reconcile_once() {
    let (index, mut updates) = make_index();
    <Index as IndexNamespacedResource<linkerd_k8s_api::Server>>::apply(
        &mut index.write(),
        make_server("ns", "server", 8080, [], [], None),
    );

    let mk_rl = |name: &str, ts: &str| linkerd_k8s_api::HttpLocalRateLimitPolicy {
        metadata: k8s_core_api::ObjectMeta {
            namespace: Some("ns".to_string()),
            name: Some(name.to_string()),
            creation_timestamp: Some(k8s_core_api::Time(ts.parse().unwrap())),
            ..Default::default()
        },
        spec: linkerd_k8s_api::RateLimitPolicySpec {
            target_ref: linkerd_k8s_api::LocalTargetRef {
                group: Some("policy.linkerd.io".to_string()),
                kind: "Server".to_string(),
                name: "server".to_string(),
            },
            total: Some(linkerd_k8s_api::Limit {
                requests_per_second: 100,
            }),
            identity: None,
            overrides: None,
        },
        status: None,
    };
    let older = mk_rl("older", "2026-01-01T00:00:00Z");
    let newer = mk_rl("newer", "2026-01-02T00:00:00Z");
    index
        .write()
        .reset(vec![newer.clone(), older], Default::default());

    let mut statuses = std::collections::HashMap::new();
    while let Ok(update) = updates.try_recv() {
        let k8s_core_api::Patch::Merge(patch) = update.patch else {
            panic!("expected merge patch");
        };
        assert!(
            statuses
                .insert(
                    update.id.gkn.name.to_string(),
                    patch["status"]["conditions"][0]["status"]
                        .as_str()
                        .unwrap()
                        .to_string(),
                )
                .is_none(),
            "duplicate ratelimit patch"
        );
    }
    assert_eq!(statuses["older"], "True");
    assert_eq!(statuses["newer"], "False");

    // Removing the older winner promotes the newer policy in one reconcile.
    let removed = [(
        "ns".to_string(),
        ["older".to_string()].into_iter().collect(),
    )]
    .into_iter()
    .collect();
    index.write().reset(vec![newer], removed);
    let update = updates.try_recv().expect("newer should be promoted");
    assert_eq!(update.id.gkn.name.as_ref(), "newer");
    let k8s_core_api::Patch::Merge(patch) = update.patch else {
        panic!("expected merge patch");
    };
    assert_eq!(patch["status"]["conditions"][0]["status"], "True");
    assert!(updates.try_recv().is_err());

    // EgressNetwork batch reset reconciles once per reset.
    let mk_egress = |name: &str| linkerd_k8s_api::EgressNetwork {
        metadata: k8s_core_api::ObjectMeta {
            namespace: Some("ns".to_string()),
            name: Some(name.to_string()),
            ..Default::default()
        },
        spec: linkerd_k8s_api::EgressNetworkSpec {
            traffic_policy: linkerd_k8s_api::egress_network::TrafficPolicy::Allow,
            networks: None,
        },
        status: None,
    };
    index.write().reset(
        vec![mk_egress("net-a"), mk_egress("net-b")],
        Default::default(),
    );
    let mut nets = HashSet::new();
    while let Ok(update) = updates.try_recv() {
        if update.id.gkn.kind == "EgressNetwork" {
            assert!(nets.insert(update.id.gkn.name.to_string()));
        }
    }
    assert_eq!(nets.len(), 2);
}
