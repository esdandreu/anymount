use std::path::Path;

use serde::de::DeserializeOwned;

use super::read_config::ReadConfigError;

#[derive(Clone, Copy, Debug)]
pub enum ConfigFormat {
    Toml,
    Json,
    Yaml,
}

impl ConfigFormat {
    pub fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()? {
            "toml" => Some(Self::Toml),
            "json" => Some(Self::Json),
            "yaml" | "yml" => Some(Self::Yaml),
            _ => None,
        }
    }

    pub fn deserialize<T: DeserializeOwned>(
        &self,
        contents: &str,
    ) -> Result<T, ReadConfigError> {
        match self {
            Self::Toml => {
                toml::from_str(contents).map_err(|error: toml::de::Error| {
                    error.span().map_or(
                        ReadConfigError::CannotDeserialize,
                        |span| ReadConfigError::CannotDeserializeAtOffset {
                            offset: span.start,
                        },
                    )
                })
            }
            Self::Json => serde_json::from_str(contents).map_err(
                |error: serde_json::Error| {
                    if error.line() == 0 {
                        ReadConfigError::CannotDeserialize
                    } else {
                        ReadConfigError::CannotDeserializeAtLine {
                            line: error.line(),
                            column: error.column(),
                        }
                    }
                },
            ),
            Self::Yaml => serde_yaml::from_str(contents).map_err(
                |error: serde_yaml::Error| {
                    error.location().map_or(
                        ReadConfigError::CannotDeserialize,
                        |location| ReadConfigError::CannotDeserializeAtLine {
                            line: location.line(),
                            column: location.column(),
                        },
                    )
                },
            ),
        }
    }
}
