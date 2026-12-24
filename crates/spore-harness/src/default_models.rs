//! Ordered session defaults. Explicit slots replace the legacy two-route defaults.
use crate::{config::Config, roles::RoleRoute};
use serde::{Deserialize, Serialize};
use spore_models::{ReasoningEffort, http::Kind};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DefaultModel {
    #[serde(serialize_with = "serialize_provider")]
    pub provider: Kind,
    pub model: String,
    #[serde(default)]
    pub thinking: Option<ReasoningEffort>,
}

fn serialize_provider<S: serde::Serializer>(
    provider: &Kind,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(crate::roles::provider_name(*provider))
}

impl DefaultModel {
    pub fn validate(&self, config: &Config) -> Result<(), String> {
        RoleRoute {
            provider: self.provider,
            model: self.model.clone(),
        }
        .validate()?;
        if let Some(effort) = self.thinking {
            let mut provider = spore_models::http::HttpProvider::new(
                self.provider,
                &self.model,
                spore_models::auth::Secret::new(String::new()),
                (self.provider == Kind::OpenAiCompatible && config.provider == Some(self.provider))
                    .then_some(config.endpoint.as_deref())
                    .flatten(),
                Some("capability-check".into()),
            )
            .map_err(|error| error.to_string())?;
            if matches!(self.provider, Kind::OpenCode | Kind::OpenCodeGo)
                && let Some(plan) = crate::model_discovery::reasoning_plan(
                    &self.provider,
                    &config.state_dir,
                    &self.model,
                )
            {
                provider = provider.with_reasoning_plan(Some(plan));
            } else if self.provider == Kind::OpenAiCompatible {
                provider = provider.with_reasoning_plan(
                    crate::model_discovery::compatible_reasoning_plan(
                        &config.state_dir,
                        (config.provider == Some(self.provider))
                            .then_some(config.endpoint.as_deref())
                            .flatten(),
                        &self.model,
                    ),
                );
            }
            provider
                .with_reasoning(Some(effort))
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct DefaultModels {
    pub primary: Option<DefaultModel>,
    pub secondary: Option<DefaultModel>,
    pub tertiary: Option<DefaultModel>,
    pub quaternary: Option<DefaultModel>,
    pub quinary: Option<DefaultModel>,
    pub senary: Option<DefaultModel>,
    pub septenary: Option<DefaultModel>,
}

impl DefaultModels {
    pub fn route_mut(&mut self, provider: Kind, model: &str) -> Option<&mut DefaultModel> {
        [
            &mut self.primary,
            &mut self.secondary,
            &mut self.tertiary,
            &mut self.quaternary,
            &mut self.quinary,
            &mut self.senary,
            &mut self.septenary,
        ]
        .into_iter()
        .filter_map(Option::as_mut)
        .find(|route| route.provider == provider && route.model == model)
    }

    pub fn routes(&self) -> impl Iterator<Item = (&'static str, &DefaultModel)> {
        [
            ("primary", &self.primary),
            ("secondary", &self.secondary),
            ("tertiary", &self.tertiary),
            ("quaternary", &self.quaternary),
            ("quinary", &self.quinary),
            ("senary", &self.senary),
            ("septenary", &self.septenary),
        ]
        .into_iter()
        .filter_map(|(slot, route)| route.as_ref().map(|route| (slot, route)))
    }

    pub fn routes_mut(&mut self) -> impl Iterator<Item = (&'static str, &mut DefaultModel)> {
        [
            ("primary", &mut self.primary),
            ("secondary", &mut self.secondary),
            ("tertiary", &mut self.tertiary),
            ("quaternary", &mut self.quaternary),
            ("quinary", &mut self.quinary),
            ("senary", &mut self.senary),
            ("septenary", &mut self.septenary),
        ]
        .into_iter()
        .filter_map(|(slot, route)| route.as_mut().map(|route| (slot, route)))
    }
}

impl Config {
    pub fn effective_default_models(&self) -> DefaultModels {
        self.default_models
            .clone()
            .or_else(|| self.launch_default_models.clone())
            .unwrap_or_else(|| DefaultModels {
                primary: self.provider.map(|provider| DefaultModel {
                    provider,
                    model: self.model_id().into(),
                    thinking: self.reasoning_effort,
                }),
                secondary: self.fallback.as_ref().map(|route| DefaultModel {
                    provider: route.provider,
                    model: route.model.clone(),
                    thinking: self.reasoning_effort,
                }),
                ..Default::default()
            })
    }
}
