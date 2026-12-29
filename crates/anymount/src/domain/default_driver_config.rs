use super::DriverConfig;

/// Registers a default driver candidate; the highest priority wins.
///
/// Extension crates can submit a higher-priority candidate via `inventory`.
pub struct DefaultDriverConfig {
    pub priority: i32,
    pub config: &'static dyn DriverConfig,
}

inventory::collect!(DefaultDriverConfig);
