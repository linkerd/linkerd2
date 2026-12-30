package servicemirror

import (
	"net"
	"net/http"
	"net/http/httptest"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/linkerd/linkerd2/controller/gen/apis/link/v1alpha3"
)

// Test that the probe time is bounded.
func TestProbeWorkerMinPeriod(t *testing.T) {
	// Count every probe the gateway receives.
	var probes atomic.Int64
	gateway := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		probes.Add(1)
	}))
	defer gateway.Close()
	host, port, err := net.SplitHostPort(gateway.Listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}

	// Run it for 3s.
	metrics, err := NewProbeMetricVecs().NewWorkerMetrics("min-period")
	if err != nil {
		t.Fatal(err)
	}
	spec := &v1alpha3.ProbeSpec{Path: "/ready", Port: port, Period: "1ms", Timeout: "100ms", FailureThreshold: "3"}
	pw := NewProbeWorker(host, spec, metrics, "min-period")
	go pw.run()
	time.Sleep(3 * time.Second)
	close(pw.stopCh)

	// A 1s minimum allows about 2 probes in 3s; 3 leaves room for jitter.
	if got := probes.Load(); got > 3 {
		t.Fatalf("%d probes in 3s with a 1ms period, want at most 3", got)
	}
}

// A non-positive timeout must not disable the HTTP client timeout: a hung
// gateway would otherwise block the probe loop (and Stop) forever.
func TestProbeWorkerNonPositiveTimeout(t *testing.T) {
	release := make(chan struct{})
	gateway := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		select {
		case <-release:
		case <-r.Context().Done():
		}
	}))
	defer gateway.Close()
	defer close(release)
	host, port, err := net.SplitHostPort(gateway.Listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}

	for _, timeout := range []string{"-1s", "0s"} {
		spec := &v1alpha3.ProbeSpec{Path: "/ready", Port: port, Period: "3s", Timeout: timeout, FailureThreshold: "3"}
		// doProbe does not use metrics; construct directly to avoid
		// registering the global metric vecs a second time.
		pw := &ProbeWorker{localGatewayName: host, probeSpec: spec, RWMutex: &sync.RWMutex{}}

		done := make(chan error, 1)
		go func() { done <- pw.doProbe() }()
		select {
		case err := <-done:
			if err == nil {
				t.Fatalf("doProbe with timeout %q succeeded, want error", timeout)
			}
		case <-time.After(2 * time.Second):
			t.Fatalf("doProbe with timeout %q did not return within 2s", timeout)
		}
	}
}
