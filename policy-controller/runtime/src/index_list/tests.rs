use super::*;
use parking_lot::Mutex;

#[derive(Debug, PartialEq)]
enum Call {
    Apply(&'static str, u8),
    Delete(&'static str, String, String),
    Reset(&'static str, Vec<u8>, NamespacedRemoved),
}

struct Recorder {
    name: &'static str,
    calls: Arc<Mutex<Vec<Call>>>,
}

impl IndexNamespacedResource<u8> for Recorder {
    fn apply(&mut self, resource: u8) {
        self.calls.lock().push(Call::Apply(self.name, resource));
    }

    fn delete(&mut self, namespace: String, name: String) {
        self.calls
            .lock()
            .push(Call::Delete(self.name, namespace, name));
    }

    fn reset(&mut self, resources: Vec<u8>, removed: NamespacedRemoved) {
        self.calls
            .lock()
            .push(Call::Reset(self.name, resources, removed));
    }
}

#[test]
fn reset_forwards_complete_batches_to_each_index() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorder = |name| {
        Arc::new(RwLock::new(Recorder {
            name,
            calls: calls.clone(),
        }))
    };
    let mut indexes = IndexList::new(recorder("first"))
        .push(recorder("second"))
        .push(recorder("third"));
    let removed: NamespacedRemoved =
        [("ns".to_string(), ["old".to_string()].into_iter().collect())]
            .into_iter()
            .collect();

    for (resources, removed) in [
        (vec![1, 2], removed.clone()),
        (Vec::new(), removed),
        (Vec::new(), NamespacedRemoved::default()),
    ] {
        indexes.reset(resources.clone(), removed.clone());
        assert_eq!(
            *calls.lock(),
            ["first", "second", "third"].map(|name| Call::Reset(
                name,
                resources.clone(),
                removed.clone()
            ))
        );
        calls.lock().clear();
    }

    indexes.apply(3);
    indexes.delete("ns".to_string(), "old".to_string());
    assert_eq!(
        *calls.lock(),
        vec![
            Call::Apply("first", 3),
            Call::Apply("second", 3),
            Call::Apply("third", 3),
            Call::Delete("first", "ns".to_string(), "old".to_string()),
            Call::Delete("second", "ns".to_string(), "old".to_string()),
            Call::Delete("third", "ns".to_string(), "old".to_string()),
        ]
    );
}
