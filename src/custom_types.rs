//! Fragua-compatible custom types stored in the place itself.
//!
//! A type is a ModuleScript under `ServerStorage/Fragua/Types` whose source
//! is JSON inside `return [[...]]`. Instances are ordinary creatable backing
//! classes tagged `FraguaInstance` with a `_FraguaType` attribute, so places
//! stay interchangeable with Roblox Studio and the bundled Fragua plugin.

use rbx_dom_weak::types::{Attributes, Ref, Tags, Variant};
use rustudio_core::doc::Document;
use serde::Deserialize;
use serde_json::{json, Value as J};
use std::collections::{HashMap, HashSet};

pub const TYPE_ATTR: &str = "_FraguaType";
pub const TAG: &str = "FraguaInstance";
pub const REFERENCE_PREFIX: &str = "_FraguaRef_";
pub const MANAGED_ATTRIBUTE: &str = "_FraguaManaged";

#[derive(Clone, Debug, Deserialize)]
pub struct PropDef {
    pub name: String,
    #[serde(rename = "valueType", default)]
    pub value_type: String,
    #[serde(default)]
    pub default: J,
    #[serde(default)]
    pub category: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TypeDef {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_extends")]
    pub extends: String,
    #[serde(default = "default_icon")]
    pub icon: String,
    #[serde(default)]
    pub properties: Vec<PropDef>,
}

fn default_extends() -> String {
    "Configuration".into()
}

fn default_icon() -> String {
    "class_Configuration".into()
}

fn parse_definition(raw: &str) -> Option<TypeDef> {
    let mut def: TypeDef = serde_json::from_str(raw).ok()?;
    if def.name.is_empty() {
        def.name = def.id.clone();
    }
    Some(def)
}

fn decode_definition(source: &str) -> Option<TypeDef> {
    if let Some(start) = source.find("return [[") {
        let rest = &source[start + "return [[".len()..];
        let end = rest.find("]]")?;
        return parse_definition(rest[..end].trim());
    }
    parse_definition(source.trim())
}

fn child(doc: &Document, parent: Ref, name: &str) -> Option<Ref> {
    doc.dom.get_by_ref(parent)?.children().iter().copied().find(|r| {
        doc.dom.get_by_ref(*r).is_some_and(|i| i.name == name)
    })
}

fn types_folder(doc: &Document) -> Option<Ref> {
    let root = doc.dom.root_ref();
    let server_storage = child(doc, root, "ServerStorage")?;
    let fragua = child(doc, server_storage, "Fragua")?;
    child(doc, fragua, "Types")
}

/// Every parseable Fragua type definition currently in the place.
pub fn list(doc: &Document) -> Vec<TypeDef> {
    let Some(types) = types_folder(doc) else {
        return Vec::new();
    };
    let mut out: Vec<TypeDef> = doc
        .dom
        .descendants_of(types)
        .filter(|i| i.class == "ModuleScript" || i.class == "StringValue")
        .filter_map(|i| {
            let key = if i.class == "StringValue" { "Value" } else { "Source" };
            match i.properties.get(&rustudio_core::doc::key(key)) {
                Some(Variant::String(src)) => decode_definition(src),
                _ => None,
            }
        })
        .collect();
    out.sort_by_key(|t| t.name.to_lowercase());
    out.dedup_by(|a, b| a.id == b.id);
    out
}

fn by_id(defs: &[TypeDef]) -> HashMap<&str, &TypeDef> {
    defs.iter().map(|d| (d.id.as_str(), d)).collect()
}

/// Resolves custom inheritance until an engine class is reached, following
/// Fragua's backing-class rule. Cycles and missing definitions return `None`.
pub fn backing_class(defs: &[TypeDef], type_id: &str) -> Option<String> {
    let lookup = by_id(defs);
    let mut seen = HashSet::new();
    let mut cur = type_id.to_string();
    loop {
        if !seen.insert(cur.clone()) {
            return None;
        }
        let def = lookup.get(cur.as_str())?;
        if lookup.contains_key(def.extends.as_str()) {
            cur = def.extends.clone();
        } else if def.extends.is_empty() {
            return None;
        } else {
            return Some(def.extends.clone());
        }
    }
}

/// The resolved schema for `type_id`, parent definitions first so children
/// override inherited properties. This mirrors Fragua's custom-type
/// inheritance; engine-schema entries are not written as Attributes.
pub fn resolved_properties(defs: &[TypeDef], type_id: &str) -> Vec<PropDef> {
    let lookup = by_id(defs);
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = type_id;
    while let Some(def) = lookup.get(cur).copied() {
        if !seen.insert(def.id.clone()) {
            break;
        }
        chain.push(def);
        cur = def.extends.as_str();
    }
    chain.reverse();
    let mut order = Vec::new();
    let mut values = HashMap::new();
    for def in chain {
        for p in &def.properties {
            if !values.contains_key(&p.name) {
                order.push(p.name.clone());
            }
            values.insert(p.name.clone(), p.clone());
        }
    }
    order.into_iter().filter_map(|name| values.get(&name).cloned()).collect()
}

/// The schema defaults for `type_id`.
pub fn schema_defaults(defs: &[TypeDef], type_id: &str) -> Vec<(String, J)> {
    resolved_properties(defs, type_id)
        .into_iter()
        .map(|p| (p.name, p.default))
        .collect()
}

fn num(v: Option<&J>) -> f64 {
    v.and_then(|x| x.as_f64()).unwrap_or(0.0)
}

/// Fragua serializes rich defaults as `{__typeof = ...}` JSON. Translate the
/// shapes Attributes can hold into project-file JSON; object references and
/// tables are metadata-only and don't become Attributes.
fn project_value(value: &J) -> J {
    let Some(o) = value.as_object() else {
        return value.clone();
    };
    let Some(kind) = o.get("__typeof").and_then(|x| x.as_str()) else {
        return value.clone();
    };
    match kind {
        "Color3" => json!({ "Color3": [num(o.get("R")), num(o.get("G")), num(o.get("B"))] }),
        "BrickColor" => json!({ "BrickColor": o.get("Name").and_then(|x| x.as_str()).unwrap_or("Medium stone grey") }),
        "Vector2" => json!({ "Vector2": [num(o.get("X")), num(o.get("Y"))] }),
        "Vector3" => json!({ "Vector3": [num(o.get("X")), num(o.get("Y")), num(o.get("Z"))] }),
        "UDim" => json!({ "UDim": [num(o.get("Scale")), num(o.get("Offset"))] }),
        "UDim2" => json!({ "UDim2": [[num(o.get("XScale")), num(o.get("XOffset"))], [num(o.get("YScale")), num(o.get("YOffset"))]] }),
        "CFrame" => json!({ "CFrame": o.get("components").cloned().unwrap_or_else(|| json!([])) }),
        _ => J::Null,
    }
}

fn attr_value(class: &str, name: &str, value: &J) -> Option<Variant> {
    let value = project_value(value);
    if value.is_null() {
        return None;
    }
    let v = json!({ "Attributes": { name: value } });
    let (_, Variant::Attributes(one)) = rustudio_core::project_values::resolve(class, "Attributes", &v).ok()? else {
        return None;
    };
    one.get(name).cloned()
}

fn has_engine_property(class: &str, name: &str) -> bool {
    rustudio_core::doc::db()
        .classes
        .get(class)
        .is_some_and(|desc| rustudio_core::doc::db().superclasses_iter(desc).any(|c| c.properties.get(name).is_some()))
}

fn is_reference_property(prop: &PropDef) -> bool {
    matches!(prop.value_type.as_str(), "Instance" | "FraguaInstance")
}

/// Attributes, tags and ObjectValue reference slots for a new Fragua instance.
pub fn instance_properties(defs: &[TypeDef], type_id: &str, backing: &str) -> (Attributes, Tags, Vec<String>) {
    let mut attrs = Attributes::new();
    attrs.insert(TYPE_ATTR.into(), Variant::String(type_id.into()));
    let mut references = Vec::new();
    for prop in resolved_properties(defs, type_id) {
        if is_reference_property(&prop) {
            references.push(prop.name);
        } else if !matches!(prop.name.as_str(), "Name" | "Archivable" | "ClassName")
            && !has_engine_property(backing, &prop.name)
        {
            if let Some(v) = attr_value(backing, &prop.name, &prop.default) {
                attrs.insert(prop.name, v);
            }
        }
    }
    let mut tags = Tags::default();
    tags.push(TAG);
    (attrs, tags, references)
}

pub fn type_id_of(doc: &Document, r: Ref) -> Option<String> {
    match doc.prop(r, "Attributes") {
        Some(Variant::Attributes(attrs)) => match attrs.get(TYPE_ATTR) {
            Some(Variant::String(id)) if !id.is_empty() => Some(id.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// The custom type's display name when the registry knows it, otherwise the
/// stored type id.
pub fn display_type(doc: &Document, r: Ref) -> Option<String> {
    let id = type_id_of(doc, r)?;
    let defs = list(doc);
    Some(defs.iter().find(|d| d.id == id).map(|d| d.name.clone()).unwrap_or(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    fn module(id: &str, name: &str, extends: &str, props: &str) -> String {
        format!(
            "-- Fragua type definition: {id}\nreturn [[\n{{\"id\":\"{id}\",\"name\":\"{name}\",\"extends\":\"{extends}\",\"properties\":{props}}}\n]]\n"
        )
    }

    #[test]
    fn parses_registry_and_resolves_backing() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let ss = doc.find_child(root, "ServerStorage").unwrap();
        let fragua = doc.dom.insert(ss, InstanceBuilder::new("Folder").with_name("Fragua"));
        let types = doc.dom.insert(fragua, InstanceBuilder::new("Folder").with_name("Types"));
        doc.dom.insert(
            types,
            InstanceBuilder::new("ModuleScript").with_name("Zombie").with_property(
                "Source",
                module("Zombie", "Zombie", "Humanoid", "[{\"name\":\"IsHostile\",\"default\":true}]"),
            ),
        );
        let defs = list(&doc);
        assert_eq!(defs.len(), 1);
        assert_eq!(backing_class(&defs, "Zombie").as_deref(), Some("Humanoid"));
        assert_eq!(schema_defaults(&defs, "Zombie")[0].0, "IsHostile");
    }

    #[test]
    fn instance_properties_tag_type_and_defaults() {
        let defs = vec![TypeDef {
            id: "Zombie".into(),
            name: "Zombie".into(),
            description: String::new(),
            extends: "Humanoid".into(),
            icon: String::new(),
            properties: vec![PropDef { name: "IsHostile".into(), value_type: "boolean".into(), default: J::Bool(true), category: "AI".into() }],
        }];
        let (attrs, tags, references) = instance_properties(&defs, "Zombie", "Humanoid");
        assert!(matches!(attrs.get(TYPE_ATTR), Some(Variant::String(id)) if id == "Zombie"));
        assert!(matches!(attrs.get("IsHostile"), Some(Variant::Bool(true))));
        assert!(tags.iter().any(|t| t == TAG));
        assert!(references.is_empty());
    }

    #[test]
    fn inherited_defaults_override_and_reference_slots_are_returned() {
        let defs = vec![
            TypeDef {
                id: "Enemy".into(),
                name: "Enemy".into(),
                description: String::new(),
                extends: "Humanoid".into(),
                icon: String::new(),
                properties: vec![
                    PropDef { name: "EnemyKind".into(), value_type: "number".into(), default: json!(50), category: String::new() },
                    PropDef { name: "Target".into(), value_type: "FraguaInstance".into(), default: json!({ "__typeof": "ObjectReference", "property": "Target" }), category: String::new() },
                ],
            },
            TypeDef {
                id: "Zombie".into(),
                name: "Zombie".into(),
                description: String::new(),
                extends: "Enemy".into(),
                icon: String::new(),
                properties: vec![PropDef { name: "EnemyKind".into(), value_type: "number".into(), default: json!(100), category: String::new() }],
            },
        ];
        let (attrs, _, references) = instance_properties(&defs, "Zombie", "Humanoid");
        assert!(matches!(attrs.get("EnemyKind"), Some(Variant::Float64(v)) if *v == 100.0));
        assert_eq!(references, vec!["Target"]);
    }

    #[test]
    fn rich_fragua_defaults_become_attribute_values() {
        let defs = vec![TypeDef {
            id: "Beacon".into(),
            name: "Beacon".into(),
            description: String::new(),
            extends: "Part".into(),
            icon: String::new(),
            properties: vec![
                PropDef { name: "Tint".into(), value_type: "Color3".into(), default: json!({ "__typeof": "Color3", "R": 1, "G": 0.5, "B": 0 }), category: String::new() },
                PropDef { name: "BeaconOffset".into(), value_type: "Vector3".into(), default: json!({ "__typeof": "Vector3", "X": 1, "Y": 2, "Z": 3 }), category: String::new() },
            ],
        }];
        let (attrs, _, _) = instance_properties(&defs, "Beacon", "Part");
        assert!(matches!(attrs.get("Tint"), Some(Variant::Color3(_))));
        assert!(matches!(attrs.get("BeaconOffset"), Some(Variant::Vector3(v)) if v.x == 1.0 && v.y == 2.0 && v.z == 3.0));
    }

    #[test]
    fn string_value_type_definitions_are_read() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let ss = doc.find_child(root, "ServerStorage").unwrap();
        let fragua = doc.dom.insert(ss, InstanceBuilder::new("Folder").with_name("Fragua"));
        let types = doc.dom.insert(fragua, InstanceBuilder::new("Folder").with_name("Types"));
        doc.dom.insert(
            types,
            InstanceBuilder::new("StringValue").with_name("Zombie").with_property(
                "Value",
                r#"{"id":"Zombie","name":"Zombie","extends":"Humanoid","properties":[]}"#,
            ),
        );
        let defs = list(&doc);
        assert_eq!(defs.len(), 1);
        assert_eq!(backing_class(&defs, "Zombie").as_deref(), Some("Humanoid"));
    }

    #[test]
    fn inheritance_cycles_have_no_backing_class() {
        let defs = vec![
            TypeDef { id: "A".into(), name: "A".into(), description: String::new(), extends: "B".into(), icon: String::new(), properties: vec![] },
            TypeDef { id: "B".into(), name: "B".into(), description: String::new(), extends: "A".into(), icon: String::new(), properties: vec![] },
        ];
        assert_eq!(backing_class(&defs, "A"), None);
    }
}
