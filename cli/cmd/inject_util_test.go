package cmd

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestReadURLRejectsHTTPSDowngradeRedirect(t *testing.T) {
	httpServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte("apiVersion: v1\nkind: Pod\n"))
	}))
	defer httpServer.Close()

	httpsServer := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, httpServer.URL, http.StatusFound)
	}))
	defer httpsServer.Close()

	client := httpsClient()
	client.Transport = httpsServer.Client().Transport
	_, err := readURL(httpsServer.URL, client)
	if err == nil || !strings.Contains(err.Error(), "only HTTPS URLs are allowed") {
		t.Fatalf("expected HTTP downgrade redirect to be rejected, got %v", err)
	}
}
