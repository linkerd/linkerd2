package k8s

import (
	"sync"
	"testing"

	"k8s.io/apimachinery/pkg/labels"
)

func TestGetByNamespaceFilteredConcurrently(t *testing.T) {
	metadataAPI, err := NewFakeMetadataAPI([]string{`
apiVersion: apps/v1
kind: ReplicaSet
metadata:
  name: t2-5f79f964bc
  namespace: default
  ownerReferences:
  - apiVersion: apps/v1
    kind: Deployment
    name: t2`,
	})
	if err != nil {
		t.Fatalf("failed to create fake metadata API: %s", err)
	}
	metadataAPI.Sync(nil)

	const (
		independentCallers = 4
		numberOfCalls      = 100
	)

	var wg sync.WaitGroup
	for range independentCallers {
		wg.Go(func() {
			for range numberOfCalls {
				if _, err := metadataAPI.GetByNamespaceFiltered(
					RS, "default", "t2-5f79f964bc", labels.Everything(),
				); err != nil {
					t.Errorf("GetByNamespaceFiltered failed: %s", err)
					return
				}
			}
		})
	}
	wg.Wait()
}
