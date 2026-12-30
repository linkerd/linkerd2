package identity

import (
	"context"
	"crypto/rand"
	"crypto/x509"
	"crypto/x509/pkix"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"

	pb "github.com/linkerd/linkerd2-proxy-api/go/identity"
	"github.com/linkerd/linkerd2/pkg/tls"
	"k8s.io/apimachinery/pkg/runtime"
)

// noopRecorder mirrors the event recorder wired up in
// controller/cmd/identity/main.go; it only needs to be callable.
func noopRecorder(runtime.Object, string, string, string) {}

func TestServiceNotReady(t *testing.T) {
	// ch := make(chan tls.Issuer, 1)
	svc := NewService(&fakeValidator{"successful-result", nil}, nil, nil, nil, "", "", "")
	req := &pb.CertifyRequest{
		Identity:                  "some-identity",
		Token:                     []byte{},
		CertificateSigningRequest: []byte{},
	}

	_, err := svc.Certify(context.TODO(), req)

	expectedError := "rpc error: code = Unavailable desc = cert issuer not ready yet"

	if err != nil {
		if err.Error() != expectedError {
			t.Fatalf("Expected error string\"%s\", got \"%s\"", expectedError, err)
		}
	} else {
		t.Fatalf("Expected error but got got nothing")
	}
}

func TestInvalidRequestArguments(t *testing.T) {
	svc := NewService(&fakeValidator{"successful-result", nil}, nil, nil, nil, "", "", "")
	svc.updateIssuer(&fakeIssuer{tls.Crt{}, nil})
	fakeData := "fake-data"
	invalidCsr := func() *pb.CertifyRequest {
		return &pb.CertifyRequest{
			Identity:                  fakeData,
			Token:                     []byte(fakeData),
			CertificateSigningRequest: []byte(fakeData),
		}
	}

	reqNoIdentity := invalidCsr()
	reqNoIdentity.Identity = ""

	reqNoToken := invalidCsr()
	reqNoToken.Token = []byte{}

	reqNoCsr := invalidCsr()
	reqNoCsr.CertificateSigningRequest = []byte{}

	testCases := []struct {
		input         *pb.CertifyRequest
		expectedError string
	}{
		{reqNoIdentity, "rpc error: code = InvalidArgument desc = missing identity"},
		{reqNoToken, "rpc error: code = InvalidArgument desc = missing token"},
		{reqNoCsr, "rpc error: code = InvalidArgument desc = missing certificate signing request"},
		{invalidCsr(), "rpc error: code = InvalidArgument desc = asn1: structure error: tags don't match " +
			"(16 vs {class:1 tag:6 length:97 isCompound:true}) " +
			"{optional:false explicit:false application:false private:false defaultValue:<nil> " +
			"tag:<nil> stringType:0 timeType:0 set:false omitEmpty:false} certificateRequest @2"},
	}

	for _, tc := range testCases {

		_, err := svc.Certify(context.TODO(), tc.input)
		if tc.expectedError != "" {
			if err == nil {
				t.Fatal("Expected error, got nothing")
			}
			if err.Error() != tc.expectedError {
				t.Fatalf("Expected error string\"%s\", got \"%s\"", tc.expectedError, err)
			}
		}
	}

}

func TestCertifyUniqueSerialNumbers(t *testing.T) {
	const (
		identity = "web.linkerd.serviceaccount.identity.linkerd.cluster.local"
		name     = "identity.linkerd.cluster.local"
	)

	ca, err := tls.GenerateRootCAWithDefaults(name)
	if err != nil {
		t.Fatalf("failed to generate root CA: %s", err)
	}

	svc := NewService(
		&fakeValidator{identity, nil},
		ca.Cred.CertPool(),
		nil,
		noopRecorder,
		name,
		"",
		"",
	)
	svc.updateIssuer(ca)

	key, err := tls.GenerateKey()
	if err != nil {
		t.Fatalf("failed to generate key: %s", err)
	}
	csrDER, err := x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{
		Subject:   pkix.Name{CommonName: identity},
		DNSNames:  []string{identity},
		PublicKey: &key.PublicKey,
	}, key)
	if err != nil {
		t.Fatalf("failed to create CSR: %s", err)
	}

	req := &pb.CertifyRequest{
		Identity:                  identity,
		Token:                     []byte("fake-token"),
		CertificateSigningRequest: csrDER,
	}

	// Each Certify call mimics a separate proxy asking the identity service
	// for a certificate, exactly as concurrent Certify RPCs would.
	const (
		numberOfProxies          = 8
		numberOfRequestsPerProxy = 25
	)

	serialNumbers := make(chan uint64, numberOfProxies*numberOfRequestsPerProxy)
	var wg sync.WaitGroup
	for range numberOfProxies {
		wg.Go(func() {
			for range numberOfRequestsPerProxy {
				rsp, err := svc.Certify(context.Background(), req)
				if err != nil {
					t.Errorf("Certify failed: %s", err)
					return
				}
				crt, err := x509.ParseCertificate(rsp.GetLeafCertificate())
				if err != nil {
					t.Errorf("failed to parse issued certificate: %s", err)
					return
				}
				serialNumbers <- crt.SerialNumber.Uint64()
			}
		})
	}
	wg.Wait()
	close(serialNumbers)

	// Evidence of the correctness impact: count duplicate serial numbers.
	seen := make(map[uint64]struct{})
	duplicates := 0
	for s := range serialNumbers {
		if _, ok := seen[s]; ok {
			duplicates++
		}
		seen[s] = struct{}{}
	}
	if duplicates > 0 {
		t.Errorf("%d of %d issued certificates reused an already-issued serial number", duplicates, len(seen)+duplicates)
	}
}

func TestIssuerCertTTLGaugeConcurrentAccess(t *testing.T) {
	const name = "identity.linkerd.cluster.local"
	ca, err := tls.GenerateRootCAWithDefaults(name)
	if err != nil {
		t.Fatalf("failed to generate root CA: %s", err)
	}

	dir := t.TempDir()
	crtPath := filepath.Join(dir, "issuer.crt")
	keyPath := filepath.Join(dir, "issuer.key")
	if err := os.WriteFile(crtPath, []byte(ca.Cred.EncodePEM()), 0o600); err != nil {
		t.Fatalf("failed to write issuer cert: %s", err)
	}
	if err := os.WriteFile(keyPath, []byte(ca.Cred.EncodePrivateKeyPEM()), 0o600); err != nil {
		t.Fatalf("failed to write issuer key: %s", err)
	}

	svc := NewService(
		&fakeValidator{"", nil},
		ca.Cred.CertPool(),
		&tls.Validity{},
		noopRecorder,
		name,
		crtPath,
		keyPath,
	)
	if err := svc.Initialize(); err != nil {
		t.Fatalf("failed to initialize issuer: %s", err)
	}

	// The writer goroutine replays the svc.Run goroutine reacting to issuer
	// Secret updates.
	var reloadDone atomic.Bool
	var wg sync.WaitGroup
	wg.Go(func() {
		defer reloadDone.Store(true)
		for range 200 {
			if err := svc.Initialize(); err != nil {
				t.Errorf("Initialize failed: %s", err)
				return
			}
		}
	})

	// The main test goroutine replays the prometheus scrape evaluating the
	// issuer_cert_ttl_seconds GaugeFunc (getIssuerCertTTL is exactly the
	// function the GaugeFunc invokes).
	for !reloadDone.Load() {
		svc.getIssuerCertTTL()
	}
	wg.Wait()
}
