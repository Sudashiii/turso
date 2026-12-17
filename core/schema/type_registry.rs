//! The types of a schema: the built-in types that a dialect registers, and the
//! types that users make.

use super::TypeDef;
use crate::alloc::{TryClone, TryReserveError};
use crate::ast::TypeId;
use crate::dialect::TypeCatalog;
use crate::namespace::NamespaceId;
use crate::sync::Arc;
use rustc_hash::FxHashMap as HashMap;
use std::collections::hash_map::Entry;

/// The types of a schema, by key (see `type_registry_key`).
#[derive(Debug, Default)]
pub struct TypeRegistry {
    catalog: Option<Arc<dyn TypeCatalog>>,
    // Catalog names and aliases live in the dialect. A typed expression
    // goes straight to the descriptor with its ID.
    descriptors: HashMap<u32, (String, Arc<TypeDef>)>,
    // Built-ins supplied by a dialect without a type catalog.
    builtin: HashMap<String, Arc<TypeDef>>,
    // Definitions read before the catalog, and types without a catalog ID.
    user: HashMap<String, Arc<TypeDef>>,
}

impl TypeRegistry {
    pub(super) fn set_catalog(&mut self, catalog: Arc<dyn TypeCatalog>) {
        self.catalog = Some(catalog);
        for (key, ty) in std::mem::take(&mut self.user) {
            self.insert_user(key, ty);
        }
    }

    pub(super) fn insert_descriptor(&mut self, id: TypeId, mut ty: Arc<TypeDef>) {
        let def = Arc::make_mut(&mut ty);
        def.catalog_id = Some(id);
        if let super::TypeDefKind::Enum { values, .. } = &def.kind {
            let catalog = self
                .catalog
                .as_ref()
                .expect("an enum ID belongs to a catalog");
            let (input, output) = catalog.enum_io(id, Arc::clone(values));
            def.input = Some(super::TypeInput::Bound(Arc::new(input)));
            def.output = Some(output);
        }
        let key = ty.registry_key();
        if let Some((old_key, old)) = self.descriptors.get(&id.0) {
            // ALTER TYPE and domain resolution replace the descriptor in place.
            assert!(
                !old.is_builtin() && *old_key == key,
                "duplicate catalog type ID"
            );
        }
        self.descriptors.insert(id.0, (key, ty));
    }

    pub(super) fn remove_descriptor(&mut self, id: TypeId) {
        self.descriptors.remove(&id.0);
    }

    pub fn by_id(&self, id: TypeId) -> Option<&Arc<TypeDef>> {
        self.descriptors.get(&id.0).map(|(_, ty)| ty)
    }

    pub fn get(&self, key: &str) -> Option<&Arc<TypeDef>> {
        if let Some(catalog) = &self.catalog {
            if let Some(id) = catalog.type_id(key) {
                return self.by_id(id);
            }
        }
        self.user.get(key).or_else(|| self.builtin.get(key))
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.descriptors.is_empty() && self.builtin.is_empty() && self.user.is_empty()
    }

    /// Catalog descriptors occur once, even when a type has aliases.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Arc<TypeDef>)> {
        self.descriptors
            .values()
            .map(|(key, ty)| (key, ty))
            .chain(self.builtin.iter())
            .chain(self.user.iter())
    }

    pub fn values(&self) -> impl Iterator<Item = &Arc<TypeDef>> {
        self.iter().map(|(_, type_def)| type_def)
    }

    /// The types that users made, under their keys.
    pub fn user_types(&self) -> impl Iterator<Item = (&String, &Arc<TypeDef>)> {
        self.user.iter().chain(
            self.descriptors
                .values()
                .filter(|(_, ty)| !ty.is_builtin())
                .map(|(key, ty)| (key, ty)),
        )
    }

    pub fn builtin_get(&self, key: &str) -> Option<&Arc<TypeDef>> {
        if let Some(catalog) = &self.catalog {
            return self
                .by_id(catalog.type_id(key)?)
                .filter(|ty| ty.is_builtin());
        }
        self.builtin.get(key)
    }

    /// The types that users made in `namespace`.
    pub fn types_of(&self, namespace: NamespaceId) -> impl Iterator<Item = &Arc<TypeDef>> {
        self.user_types()
            .map(|(_, ty)| ty)
            .filter(move |type_def| type_def.namespace() == Some(namespace))
    }

    pub(crate) fn builtin_values_mut(&mut self) -> impl Iterator<Item = &mut Arc<TypeDef>> {
        self.builtin.values_mut()
    }

    pub(crate) fn insert_builtin(&mut self, key: String, type_def: Arc<TypeDef>) {
        self.user.remove(&key);
        self.builtin.insert(key, type_def);
    }

    /// Adds a type that a user made, replacing the type under the same key.
    pub(crate) fn insert_user(&mut self, key: String, type_def: Arc<TypeDef>) {
        if let Some(id) = self
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.type_id(&key))
        {
            self.insert_descriptor(id, type_def);
        } else {
            self.builtin.remove(&key);
            self.user.insert(key, type_def);
        }
    }

    /// Gives `key` a new definition of the type it names.
    pub(crate) fn replace(&mut self, key: String, type_def: Arc<TypeDef>) {
        if let Some(id) = type_def.catalog_id {
            self.insert_descriptor(id, type_def);
            return;
        }
        match self.user.entry(key) {
            Entry::Occupied(mut entry) => {
                entry.insert(type_def);
            }
            Entry::Vacant(entry) => {
                self.builtin.insert(entry.into_key(), type_def);
            }
        }
    }

    pub(crate) fn remove(&mut self, key: &str) {
        if self.user.remove(key).is_none() {
            self.builtin.remove(key);
        }
    }
}

impl std::ops::Index<&str> for TypeRegistry {
    type Output = Arc<TypeDef>;

    fn index(&self, key: &str) -> &Self::Output {
        self.get(key).expect("the key names a registered type")
    }
}

impl TryClone for TypeRegistry {
    type Error = TryReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        Ok(Self {
            catalog: self.catalog.clone(),
            descriptors: self.descriptors.try_clone()?,
            builtin: self.builtin.try_clone()?,
            user: self.user.try_clone()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_def(name: &str) -> Arc<TypeDef> {
        Arc::new(TypeDef::from_domain(
            name,
            "integer",
            false,
            &[],
            None,
            format!("CREATE DOMAIN {name} AS integer"),
        ))
    }

    fn names(registry: &TypeRegistry) -> Vec<String> {
        let mut names: Vec<String> = registry.iter().map(|(key, _)| key.clone()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_user_type_replaces_a_built_in_type_with_the_same_key() {
        let mut registry = TypeRegistry::default();
        registry.insert_builtin("t".to_string(), type_def("builtin_t"));
        registry.insert_user("t".to_string(), type_def("user_t"));
        assert_eq!(names(&registry), ["t"]);
        assert_eq!(registry["t"].name, "user_t");
        assert!(registry.builtin_get("t").is_none());
    }

    #[test]
    fn a_built_in_type_replaces_a_user_type_with_the_same_key() {
        let mut registry = TypeRegistry::default();
        registry.insert_user("t".to_string(), type_def("user_t"));
        registry.insert_builtin("t".to_string(), type_def("builtin_t"));
        assert_eq!(names(&registry), ["t"]);
        assert_eq!(registry["t"].name, "builtin_t");
        assert_eq!(registry.user_types().count(), 0);
    }

    #[test]
    fn user_types_lists_only_the_types_that_users_made() {
        let mut registry = TypeRegistry::default();
        registry.insert_builtin("a".to_string(), type_def("a"));
        registry.insert_user("b".to_string(), type_def("b"));
        let user: Vec<_> = registry.user_types().map(|(key, _)| key.as_str()).collect();
        assert_eq!(user, ["b"]);
        assert_eq!(names(&registry), ["a", "b"]);
        assert!(!registry.is_empty());
    }

    #[test]
    fn replace_keeps_the_type_in_the_map_that_has_it() {
        let mut registry = TypeRegistry::default();
        registry.insert_builtin("a".to_string(), type_def("a"));
        registry.insert_user("b".to_string(), type_def("b"));
        registry.replace("a".to_string(), type_def("a2"));
        registry.replace("b".to_string(), type_def("b2"));
        assert_eq!(registry.builtin_get("a").unwrap().name, "a2");
        assert_eq!(registry.user_types().next().unwrap().1.name, "b2");
    }

    #[test]
    fn remove_removes_from_either_map() {
        let mut registry = TypeRegistry::default();
        registry.insert_builtin("a".to_string(), type_def("a"));
        registry.insert_user("b".to_string(), type_def("b"));
        registry.remove("a");
        registry.remove("b");
        assert!(registry.is_empty());
    }

    #[test]
    fn a_clone_has_both_maps() {
        let mut registry = TypeRegistry::default();
        registry.insert_builtin("a".to_string(), type_def("a"));
        registry.insert_user("b".to_string(), type_def("b"));
        let cloned = registry.try_clone().unwrap();
        assert_eq!(names(&cloned), ["a", "b"]);
        assert_eq!(cloned.user_types().count(), 1);
    }

    #[test]
    fn types_of_two_namespaces_with_the_same_name_are_two_types() {
        let mut registry = TypeRegistry::default();
        for name in ["__turso_ns1_color", "__turso_ns3_color"] {
            registry.insert_user(type_def(name).registry_key(), type_def(name));
        }
        assert_eq!(registry.user_types().count(), 2);
        assert_eq!(
            registry["__turso_ns1_color"].namespace(),
            Some(NamespaceId::new(1))
        );
        assert_eq!(
            registry["__turso_ns3_color"].namespace(),
            Some(NamespaceId::new(3))
        );
        assert!(registry.get("color").is_none());
    }

    #[test]
    fn types_of_lists_the_types_of_one_namespace() {
        let mut registry = TypeRegistry::default();
        for name in ["__turso_ns1_a", "__turso_ns1_b", "__turso_ns2_c"] {
            registry.insert_user(type_def(name).registry_key(), type_def(name));
        }
        registry.insert_builtin("d".to_string(), type_def("d"));
        let mut names: Vec<_> = registry
            .types_of(NamespaceId::new(1))
            .map(|type_def| type_def.display_name().to_string())
            .collect();
        names.sort();
        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn a_type_def_reads_its_key_from_its_name() {
        let quoted = type_def("\"__turso_ns3_My Type\"");
        assert_eq!(quoted.namespace(), Some(NamespaceId::new(3)));
        assert_eq!(quoted.display_name(), "My Type");
        assert_eq!(quoted.registry_key(), "__turso_ns3_My Type");
        let bare = type_def("color");
        assert_eq!(bare.namespace(), None);
        assert_eq!(bare.display_name(), "color");
    }
}
