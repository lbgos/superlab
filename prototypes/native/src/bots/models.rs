use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Selection {
    pub instance_id: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    options: Vec<OptionValue>,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
struct OptionValue {
    id: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Provider {
    pub instance_id: String,
    driver: String,
    display_name: Option<String>,
    enabled: bool,
    supported_runtime_modes: Option<Vec<String>>,
    pub models: Vec<Model>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Model {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    is_custom: bool,
    #[serde(default)]
    is_default: bool,
    capabilities: Option<Capabilities>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Capabilities {
    option_descriptors: Option<Vec<Descriptor>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Descriptor {
    id: String,
    role: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    current_value: Option<Value>,
    options: Option<Vec<Choice>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Choice {
    id: String,
    label: String,
    #[serde(default)]
    is_default: bool,
}

pub(super) fn catalog(value: Value) -> Option<Vec<Provider>> {
    let mut providers: Vec<Provider> = serde_json::from_value(value).ok()?;
    providers.retain(|p| {
        p.enabled
            && !p.models.is_empty()
            && p.supported_runtime_modes.as_ref().is_none_or(|m| m.iter().any(|mode| mode == "full-access"))
    });
    Some(providers)
}

impl Provider {
    pub fn label(&self) -> &str {
        self.display_name.as_deref().filter(|s| !s.is_empty()).unwrap_or(&self.driver)
    }

    pub fn select(&self, index: Option<usize>) -> Selection {
        let model = index
            .and_then(|i| self.models.get(i))
            .or_else(|| self.models.iter().find(|m| m.is_default))
            .unwrap_or(&self.models[0]);
        Selection { instance_id: self.instance_id.clone(), model: model.slug.clone(), ..Default::default() }
    }
}

impl Selection {
    pub fn provider<'a>(&self, providers: &'a [Provider]) -> Option<&'a Provider> {
        providers.iter().find(|p| p.instance_id == self.instance_id)
    }

    pub fn model<'a>(&self, providers: &'a [Provider]) -> Option<&'a Model> {
        self.provider(providers)?.models.iter().find(|m| m.slug == self.model)
    }

    pub fn effort<'a>(&self, providers: &'a [Provider]) -> Option<&'a Descriptor> {
        self.model(providers)?.capabilities.as_ref()?.option_descriptors.as_ref()?.iter().find(|d| {
            d.role.as_deref() == Some("reasoning") && (d.kind == "boolean" || d.kind == "select" && d.options.is_some())
        })
    }

    pub fn set_effort(&mut self, providers: &[Provider], value: Option<Value>) {
        let Some(d) = self.effort(providers) else { return };
        self.options.retain(|v| v.id != d.id);
        if let Some(value) = value {
            self.options.push(OptionValue { id: d.id.clone(), value });
        }
    }
}

impl Descriptor {
    pub fn choices(&self) -> Vec<(Value, &str)> {
        if self.kind == "boolean" {
            return vec![(Value::Bool(true), "On"), (Value::Bool(false), "Off")];
        }
        self.options.iter().flatten().map(|o| (Value::String(o.id.clone()), o.label.as_str())).collect()
    }

    pub fn label(&self, model: &Selection) -> &str {
        let selected = model.options.iter().find(|v| v.id == self.id).map(|v| &v.value).or(self.current_value.as_ref());
        if let Some(value) = selected {
            return self.choices().into_iter().find(|(v, _)| v == value).map_or("Unavailable", |(_, label)| label);
        }
        self.options.iter().flatten().find(|o| o.is_default).map_or("Default", |o| &o.label)
    }
}

// Match the serving instance order and model choices in rejects' botTemplateModels.
pub(super) fn preset(
    providers: &[Provider],
    name: &str,
    current: &Selection,
    worker: Option<&Selection>,
) -> Option<(Selection, Option<Selection>)> {
    let find = |slugs: &[&str]| {
        slugs.iter().find_map(|slug| {
            let p = providers
                .iter()
                .filter(|p| p.driver != "codex" && p.models.iter().any(|m| m.slug == *slug))
                .min_by_key(|p| {
                    if p.models.iter().any(|m| m.slug == *slug && m.is_custom) {
                        0
                    } else if p.models.iter().any(|m| m.is_custom) {
                        2
                    } else {
                        1
                    }
                })?;
            Some(
                [Some(current), worker]
                    .into_iter()
                    .flatten()
                    .find(|s| s.instance_id == p.instance_id && s.model == *slug)
                    .cloned()
                    .unwrap_or_else(|| Selection {
                        instance_id: p.instance_id.clone(),
                        model: slug.to_string(),
                        ..Default::default()
                    }),
            )
        })
    };
    let light = || find(&["deepseek-v4.1-flash", "zai-glm-5-3-flash", "zai-glm-5-3"]);
    let opus = || find(&["claude-opus-5-5"]);
    match name {
        "light" => Some((light()?, None)),
        "opus" => Some((opus()?, None)),
        "lead" => Some((opus()?, Some(light()?))),
        _ => None,
    }
}
