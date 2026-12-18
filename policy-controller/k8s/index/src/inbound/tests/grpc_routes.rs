use super::*;

#[test]
fn server_with_default_route() {
    let test = TestConfig::default();
    // Create pod.
    let mut pod = mk_pod("ns-0", "pod-0", Some(("container-0", None)));
    pod.labels_mut()
        .insert("app".to_string(), "app-0".to_string());
    test.index.write().apply(pod);

    let mut rx = test
        .index
        .write()
        .pod_server_rx("ns-0", "pod-0", 8080.try_into().unwrap())
        .expect("pod-0.ns-0 should exist");
    assert_eq!(*rx.borrow_and_update(), test.default_server());

    // Create server.
    test.index.write().apply(mk_server(
        "ns-0",
        "srv-8080",
        Port::Number(8080.try_into().unwrap()),
        Some(("app", "app-0")),
        Some(("app", "app-0")),
        Some(k8s::policy::server::ProxyProtocol::Grpc),
    ));
    assert!(rx.has_changed().unwrap());
    assert_eq!(
        *rx.borrow_and_update(),
        InboundServer {
            reference: ServerRef::Server("srv-8080".to_string()),
            authorizations: Default::default(),
            ratelimit: None,
            protocol: ProxyProtocol::Grpc,
            http_routes: mk_default_http_routes(),
            grpc_routes: mk_default_grpc_routes(),
        },
    );
}

#[test]
fn route_survives_removal_of_last_server() {
    let test = TestConfig::default();
    let srv = mk_server(
        "ns-0",
        "srv-8080",
        Port::Number(8080.try_into().unwrap()),
        Some(("app", "app-0")),
        None::<(&str, &str)>,
        Some(k8s::policy::server::ProxyProtocol::Grpc),
    );
    let route = k8s::gateway::GRPCRoute {
        metadata: k8s::ObjectMeta {
            namespace: Some("ns-0".into()),
            name: Some("route-0".into()),
            ..Default::default()
        },
        spec: k8s::gateway::GrpcRouteSpec {
            parent_refs: Some(vec![k8s::gateway::GrpcRouteParentRefs {
                group: Some("policy.linkerd.io".into()),
                kind: Some("Server".into()),
                namespace: None,
                name: "srv-8080".into(),
                section_name: None,
                port: None,
            }]),
            hostnames: None,
            rules: Some(vec![]),
            use_default_gateways: None,
        },
        status: Some(k8s::gateway::GrpcRouteStatus {
            parents: vec![k8s::gateway::GrpcRouteStatusParents {
                parent_ref: k8s::gateway::GrpcRouteStatusParentsParentRef {
                    group: Some("policy.linkerd.io".into()),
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
        }),
    };

    test.index.write().apply(srv.clone());
    test.index.write().apply(route);
    // Deleting the last Server in a podless namespace must not drop the
    // namespace while GRPCRoutes remain indexed.
    <Index as IndexNamespacedResource<k8s::policy::Server>>::delete(
        &mut test.index.write(),
        "ns-0".into(),
        "srv-8080".into(),
    );
    test.index.write().apply(srv);
    let mut pod = mk_pod("ns-0", "pod-0", Some(("container-0", None)));
    pod.labels_mut().insert("app".into(), "app-0".into());
    test.index.write().apply(pod);
    let rx = test
        .index
        .write()
        .pod_server_rx("ns-0", "pod-0", 8080.try_into().unwrap())
        .unwrap();
    assert!(rx.borrow().grpc_routes.keys().any(|r| matches!(
        r,
        RouteRef::Resource(gkn) if gkn.name.as_ref() == "route-0"
    )));
}
