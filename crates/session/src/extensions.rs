use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// State other crates keep per session, one value per type.
#[derive(Default)]
pub(crate) struct Extensions(Mutex<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>);

impl Extensions {
    pub(crate) fn get_or_default<T: Default + Send + Sync + 'static>(&self) -> Arc<T> {
        let mut values = self.0.lock().unwrap();
        let value = values
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Arc::new(T::default()));
        Arc::clone(value)
            .downcast::<T>()
            .expect("an extension is stored under its own type id")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::Extensions;

    #[test]
    fn each_type_gets_one_shared_value() {
        let extensions = Extensions::default();
        extensions
            .get_or_default::<Mutex<Vec<u8>>>()
            .lock()
            .unwrap()
            .push(7);
        assert_eq!(
            *extensions
                .get_or_default::<Mutex<Vec<u8>>>()
                .lock()
                .unwrap(),
            [7]
        );
        assert_eq!(
            *extensions.get_or_default::<Mutex<String>>().lock().unwrap(),
            ""
        );
    }
}
