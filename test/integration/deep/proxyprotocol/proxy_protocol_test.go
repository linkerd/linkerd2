package proxyprotocol

import (
	"context"
	"fmt"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/linkerd/linkerd2/testutil"
)

var TestHelper *testutil.TestHelper

func TestMain(m *testing.M) {
	TestHelper = testutil.NewTestHelper()
	// Block test execution until control plane is running
	TestHelper.WaitUntilDeployReady(testutil.LinkerdDeployReplicasEdge)
	os.Exit(m.Run())
}

// TestProxyProtocol checks that the proxy sends a PROXY protocol v2 header to
// the application. The server is nginx, which returns the values in the header.
func TestProxyProtocol(t *testing.T) {
	ctx := context.Background()
	TestHelper.WithDataPlaneNamespace(ctx, "proxy-protocol-test", map[string]string{}, t, func(t *testing.T, ns string) {
		for _, file := range []string{"testdata/server.yaml", "testdata/client.yaml"} {
			out, err := TestHelper.Kubectl("", "apply", "-f", file, "-n", ns)
			if err != nil {
				testutil.AnnotatedFatalf(t, "unexpected error", "unexpected error: %v\noutput:\n%s", err, out)
			}
		}
		for _, deploy := range []string{"server", "meshed-client", "unmeshed-client"} {
			checkPods(t, ns, deploy)
		}

		t.Run("meshed client sends its address and identity", func(t *testing.T) {
			id := fmt.Sprintf("default.%s.serviceaccount.identity.linkerd.cluster.local", ns)
			checkHeader(t, ns, "meshed-client", id)
		})

		t.Run("unmeshed client sends only its address", func(t *testing.T) {
			checkHeader(t, ns, "unmeshed-client", "")
		})

		// Port 8081 is not opaque, so the proxy must refuse the connection.
		t.Run("port that is not opaque is refused", func(t *testing.T) {
			out, err := curl(ns, "meshed-client", "-o", "/dev/null", "-w", "%{http_code}", "http://server:8081")
			if err != nil {
				testutil.AnnotatedFatalf(t, "unexpected error", "unexpected error: %v\noutput:\n%s", err, out)
			}
			if out != "502" {
				testutil.AnnotatedFatalf(t, "unexpected status", "expected status 502, got %q", out)
			}

			logs, err := TestHelper.Kubectl("", "logs", "deploy/server", "-c", "linkerd-proxy", "-n", ns)
			if err != nil {
				testutil.AnnotatedFatalf(t, "unexpected error", "unexpected error: %v\noutput:\n%s", err, logs)
			}
			if !strings.Contains(logs, "Refusing connection on PROXY protocol port") {
				testutil.AnnotatedFatalf(t, "no refusal in proxy logs", "expected a refusal in the server proxy logs:\n%s", logs)
			}
		})
	})
}

// checkHeader checks the client address and identity that nginx got in the
// header. An empty id means no identity.
func checkHeader(t *testing.T, ns, client, id string) {
	t.Helper()

	var out string
	err := testutil.RetryFor(30*time.Second, func() error {
		var err error
		out, err = curl(ns, client, "-f", "http://server:8080")
		return err
	})
	if err != nil {
		testutil.AnnotatedFatalf(t, "unexpected error", "unexpected error: %v\noutput:\n%s", err, out)
	}

	// The TLV value is the 0x01 subtype byte and then the identity.
	tlv := ""
	if id != "" {
		tlv = "\x01" + id
	}

	// A dual-stack pod has two IPs. Accept either one.
	ips := podIPs(t, ns, client)
	for _, ip := range ips {
		if out == fmt.Sprintf("address=%s identity=%s\n", ip, tlv) {
			return
		}
	}
	testutil.AnnotatedFatalf(t, "unexpected response",
		"expected an address in %v and identity %q, got %q", ips, id, out)
}

func curl(ns, client string, args ...string) (string, error) {
	cmd := []string{"exec", "deploy/" + client, "-c", "curl", "-n", ns, "--",
		"curl", "-sS", "--max-time", "10"}
	return TestHelper.Kubectl("", append(cmd, args...)...)
}

func podIPs(t *testing.T, ns, deploy string) []string {
	t.Helper()

	pods, err := TestHelper.GetPodsForDeployment(context.Background(), ns, deploy)
	if err != nil || len(pods) != 1 {
		testutil.AnnotatedFatalf(t, "unexpected pods", "expected one pod for %s, got %d: %v", deploy, len(pods), err)
	}
	var ips []string
	for _, ip := range pods[0].Status.PodIPs {
		ips = append(ips, ip.IP)
	}
	return ips
}

func checkPods(t *testing.T, ns, deploy string) {
	t.Helper()

	if err := TestHelper.CheckPods(context.Background(), ns, deploy, 1); err != nil {
		//nolint:errorlint
		if rce, ok := err.(*testutil.RestartCountError); ok {
			testutil.AnnotatedWarn(t, "CheckPods timed-out", rce)
		} else {
			testutil.AnnotatedError(t, "CheckPods timed-out", err)
		}
	}
}
