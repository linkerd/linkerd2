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
	logging "github.com/sirupsen/logrus"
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

// A probe that gets a non-200 response must still close the response body.
// Leaving it open keeps the connection out of the transport's idle pool, so
// every probe has to dial a new one -- and probes repeat on a ticker for as
// long as the gateway stays unhealthy, with a period as short as a second.
func TestDoProbeClosesBodyOnUnexpectedStatus(t *testing.T) {
	var conns atomic.Int64
	gateway := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusServiceUnavailable)
		// An unhealthy gateway generally serves a body alongside the error
		// status. It matters here: a zero-length body is consumed by the
		// transport before the caller sees it, so the connection is recycled
		// whether or not the body is closed, and the leak only shows up once
		// there is something left to read.
		if _, err := w.Write([]byte("Service Unavailable")); err != nil {
			t.Errorf("failed to write probe response: %s", err)
		}
	}))
	gateway.Config.ConnState = func(_ net.Conn, state http.ConnState) {
		if state == http.StateNew {
			conns.Add(1)
		}
	}
	gateway.Start()
	defer gateway.Close()

	host, port, err := net.SplitHostPort(gateway.Listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}

	// Build the worker directly rather than through NewProbeWorker: doProbe
	// needs only the gateway address and the probe spec, and NewProbeWorker
	// registers Prometheus collectors that another test in this package
	// already registers, which panics on the second registration.
	pw := &ProbeWorker{
		localGatewayName: host,
		RWMutex:          &sync.RWMutex{},
		probeSpec: &v1alpha3.ProbeSpec{
			Path:             "/ready",
			Port:             port,
			Timeout:          "100ms",
			FailureThreshold: "3",
		},
		log: logging.WithField("probe-key", "body-leak"),
	}

	const probes = 5
	for i := range probes {
		if err := pw.doProbe(); err == nil {
			t.Fatalf("probe %d: expected an error for a 503 response, got none", i)
		}
	}

	// Closing the body returns the connection to the idle pool, so the probes
	// share connections. Leaving it open pins each one, forcing a fresh dial
	// every time: the failure mode is exactly one connection per probe. How
	// many get reused varies with timing, so assert only that reuse happens.
	if got := conns.Load(); got >= probes {
		t.Errorf("gateway saw %d connections for %d probes; none were reused, so the response body is being leaked", got, probes)
	}
}
