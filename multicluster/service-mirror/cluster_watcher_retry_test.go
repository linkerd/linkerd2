package servicemirror

import (
	"context"
	"errors"
	"testing"

	"github.com/linkerd/linkerd2/controller/k8s"
	consts "github.com/linkerd/linkerd2/pkg/k8s"
	logging "github.com/sirupsen/logrus"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/client-go/kubernetes/fake"
	clienttesting "k8s.io/client-go/testing"
	"k8s.io/client-go/util/workqueue"
)

func TestFederatedServiceUpdateRetried(t *testing.T) {
	for env, expected := range map[*testEnvironment]string{
		joinFederatedService(): "service-one@other,service-one@" + clusterName,
		leftFederatedService:   "service-one@other",
	} {
		localAPI, err := k8s.NewFakeAPIWithL5dClient(env.localResources...)
		if err != nil {
			t.Fatal(err)
		}
		localAPI.Sync(nil)
		updates := 0
		localAPI.Client.(*fake.Clientset).PrependReactor("update", "services",
			func(clienttesting.Action) (bool, runtime.Object, error) {
				updates++
				return updates == 1, nil, errors.New("etcdserver: request timed out")
			})

		watcher := RemoteClusterServiceWatcher{
			link:           &env.link,
			localAPIClient: localAPI,
			linksAPIClient: k8s.NewNamespacedAPI(nil, nil, localAPI.L5dClient, "default", "local", k8s.Link),
			log:            logging.WithField("cluster", clusterName),
			eventsQueue:    workqueue.NewTypedRateLimitingQueue(workqueue.DefaultTypedControllerRateLimiter[any]()),
		}
		for range 2 {
			watcher.eventsQueue.Add(env.events[0])
			watcher.processNextEvent(context.Background())
			watcher.eventsQueue.Done(env.events[0])
		}

		svc, err := localAPI.Client.CoreV1().Services("ns1").Get(context.Background(), "service-one-federated", metav1.GetOptions{})
		if err != nil {
			t.Fatal(err)
		}
		if members := svc.Annotations[consts.RemoteDiscoveryAnnotation]; members != expected {
			t.Errorf("expected members %q, got %q", expected, members)
		}
	}
}
