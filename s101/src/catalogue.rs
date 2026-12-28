//! The IHO Feature Catalogue: the S-101 classes and attributes, and the S-57
//! names behind them.

use std::collections::HashMap;

use quick_xml::events::Event;

/// An attribute of a class, or of a complex attribute.
#[derive(Debug, Clone, Default)]
pub struct Binding {
    pub attribute: String,
    pub lower: u32,
    /// At most one value. Otherwise the rules read a list.
    pub single: bool,
    pub sequential: bool,
    /// Empty when each value is permitted.
    pub permitted: Vec<i64>,
}

#[derive(Debug, Default)]
pub struct Catalogue {
    /// Class → its attributes.
    pub(crate) features: HashMap<String, Vec<Binding>>,
    pub(crate) information: HashMap<String, Vec<Binding>>,
    pub(crate) complex: HashMap<String, Vec<Binding>>,
    /// Attribute → the type of its value, `enumeration`.
    pub(crate) simple: HashMap<String, String>,
    pub(crate) roles: Vec<String>,
    /// S-57 class → the S-101 classes that name it.
    feature_alias: HashMap<String, Vec<String>>,
    attribute_alias: HashMap<String, Vec<String>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Feature,
    Information,
    Complex,
    Simple,
    Role,
}

/// The catalogue entry being read.
struct Entry {
    kind: Kind,
    code: String,
    value_type: String,
    aliases: Vec<String>,
    bindings: Vec<Binding>,
}

impl Catalogue {
    pub fn parse(xml: &str) -> Result<Self, String> {
        let mut out = Self::default();
        let mut reader = quick_xml::Reader::from_str(xml);
        reader.config_mut().expand_empty_elements = true;
        // The elements around the present one, inside an entry.
        let mut path: Vec<String> = Vec::new();
        let mut entry: Option<Entry> = None;
        loop {
            match reader.read_event().map_err(|e| format!("feature catalogue: {e}"))? {
                Event::Eof => break,
                Event::Start(tag) => {
                    let name = String::from_utf8_lossy(tag.local_name().as_ref()).into_owned();
                    let kind = match name.as_str() {
                        "S100_FC_FeatureType" => Some(Kind::Feature),
                        "S100_FC_InformationType" => Some(Kind::Information),
                        "S100_FC_ComplexAttribute" => Some(Kind::Complex),
                        "S100_FC_SimpleAttribute" => Some(Kind::Simple),
                        "S100_FC_Role" => Some(Kind::Role),
                        _ => None,
                    };
                    if let Some(kind) = kind {
                        path.clear();
                        entry = Some(Entry {
                            kind,
                            code: String::new(),
                            value_type: String::new(),
                            aliases: Vec::new(),
                            bindings: Vec::new(),
                        });
                        continue;
                    }
                    let Some(e) = &mut entry else { continue };
                    let attribute = |key: &str| {
                        tag.try_get_attribute(key).ok().flatten().map(|v| String::from_utf8_lossy(&v.value).into_owned())
                    };
                    match name.as_str() {
                        "attributeBinding" | "subAttributeBinding" => e.bindings.push(Binding {
                            sequential: attribute("sequential").as_deref() == Some("true"),
                            ..Default::default()
                        }),
                        "attribute" if path.last().is_some_and(|p| p.ends_with("ttributeBinding")) => {
                            if let (Some(b), Some(code)) = (e.bindings.last_mut(), attribute("ref")) {
                                b.attribute = code;
                            }
                        }
                        _ => {}
                    }
                    path.push(name);
                }
                ref ev @ (Event::Text(_) | Event::GeneralRef(_)) => {
                    let text = crate::xml::whole_text(&mut reader, ev).map_err(|e| format!("feature catalogue: {e}"))?;
                    let Some(e) = &mut entry else { continue };
                    if text.is_empty() {
                        continue;
                    }
                    let path: Vec<&str> = path.iter().map(String::as_str).collect();
                    match path[..] {
                        ["code"] => e.code = text,
                        ["alias"] => e.aliases.push(text),
                        ["valueType"] => e.value_type = text,
                        ["attributeBinding" | "subAttributeBinding", "multiplicity", bound] => {
                            let (Some(b), Ok(n)) = (e.bindings.last_mut(), text.parse::<u32>()) else { continue };
                            match bound {
                                "lower" => b.lower = n,
                                "upper" => b.single = n == 1,
                                _ => {}
                            }
                        }
                        ["attributeBinding" | "subAttributeBinding", "permittedValues", "value"] => {
                            if let (Some(b), Ok(n)) = (e.bindings.last_mut(), text.parse()) {
                                b.permitted.push(n);
                            }
                        }
                        _ => {}
                    }
                }
                Event::End(_) if path.pop().is_none() => {
                    if let Some(e) = entry.take() {
                        out.add(e);
                    }
                }
                _ => {}
            }
        }
        if out.features.is_empty() || out.simple.is_empty() {
            return Err("feature catalogue: no classes in it".into());
        }
        Ok(out)
    }

    fn add(&mut self, e: Entry) {
        let aliases = match e.kind {
            Kind::Feature => Some(&mut self.feature_alias),
            Kind::Simple => Some(&mut self.attribute_alias),
            _ => None,
        };
        if let Some(map) = aliases {
            for alias in e.aliases {
                map.entry(alias).or_default().push(e.code.clone());
            }
        }
        match e.kind {
            Kind::Feature => drop(self.features.insert(e.code, e.bindings)),
            Kind::Information => drop(self.information.insert(e.code, e.bindings)),
            Kind::Complex => drop(self.complex.insert(e.code, e.bindings)),
            Kind::Simple => drop(self.simple.insert(e.code, e.value_type)),
            Kind::Role => self.roles.push(e.code),
        }
    }

    /// The S-101 class with this S-57 name. The first, where several have it.
    pub(crate) fn class_of(&self, s57: &str) -> Option<&str> {
        self.feature_alias.get(s57)?.first().map(String::as_str)
    }

    pub(crate) fn binding(&self, class: &str, attribute: &str) -> Option<&Binding> {
        self.features.get(class)?.iter().find(|b| b.attribute == attribute)
    }

    /// The attributes of `class` with this S-57 name. CATBRG is three.
    pub(crate) fn attributes_of<'a>(&'a self, class: &'a str, s57: &str) -> impl Iterator<Item = &'a Binding> {
        let names = self.attribute_alias.get(s57).map_or(&[][..], Vec::as_slice);
        names.iter().filter_map(move |name| self.binding(class, name))
    }
}
