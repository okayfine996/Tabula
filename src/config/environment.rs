//! The environments with a meaning. The field takes any text, and people fill it in both languages.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Environment {
    Local,
    Development,
    Staging,
    Production,
}

impl Environment {
    pub fn of(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "local" | "本地" => Self::Local,
            "development" | "dev" | "开发" | "开发环境" => Self::Development,
            "staging" | "stage" | "预发" | "预发布" | "预发布环境" => Self::Staging,
            "production" | "prod" | "生产" | "生产环境" | "线上" | "正式环境" => {
                Self::Production
            }
            _ => return None,
        })
    }

    /// Whether the agent has to treat the environment with this name as production. A name that is
    /// missing or unknown counts, because it can stand for anything.
    pub fn is_guarded(name: &str) -> bool {
        matches!(Self::of(name), None | Some(Self::Production))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_guard_production_and_everything_unknown() {
        for name in ["prod", "生产", " Production ", "", "正式", "test-7"] {
            assert!(Environment::is_guarded(name), "{name}");
        }
        for name in ["local", "Dev", "预发"] {
            assert!(!Environment::is_guarded(name), "{name}");
        }
    }
}
