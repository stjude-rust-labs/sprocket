//! Implementation of utility functions for reading task hints.

use anyhow::Result;
use wdl_analysis::types::PrimitiveType;
use wdl_ast::v1::TASK_HINT_CACHEABLE;
use wdl_ast::v1::TASK_HINT_MAX_CPU;
use wdl_ast::v1::TASK_HINT_MAX_CPU_ALIAS;
use wdl_ast::v1::TASK_HINT_MAX_MEMORY;
use wdl_ast::v1::TASK_HINT_MAX_MEMORY_ALIAS;
use wdl_ast::v1::TASK_HINT_PREEMPTIBLE;

use crate::Coercible;
use crate::Object;
use crate::TaskInputs;
use crate::config::CallCachingMode;
use crate::config::EvaluationConfig;
use crate::v1::task::find_key_value;
use crate::v1::task::parse_storage_value;
use crate::v1::validators::SettingSource;
use crate::v1::validators::ensure_non_negative_i64;
use crate::v1::validators::invalid_numeric_value_message;

/// Gets the `max_cpu` hint from a hints map.
pub(crate) fn max_cpu(inputs: &TaskInputs, hints: &Object) -> Option<f64> {
    find_key_value(&[TASK_HINT_MAX_CPU, TASK_HINT_MAX_CPU_ALIAS], |key| {
        inputs.hint(key).or_else(|| hints.get(key))
    })
    .map(|(_, v)| {
        v.coerce(None, &PrimitiveType::Float.into())
            .expect("type should coerce")
            .unwrap_float()
    })
}

/// Gets the `max_memory` hint from a hints map.
pub(crate) fn max_memory(inputs: &TaskInputs, hints: &Object) -> Result<Option<i64>> {
    match find_key_value(&[TASK_HINT_MAX_MEMORY, TASK_HINT_MAX_MEMORY_ALIAS], |key| {
        inputs.hint(key).or_else(|| hints.get(key))
    }) {
        Some((key, value)) => {
            let bytes = parse_storage_value(value, |raw| {
                invalid_numeric_value_message(SettingSource::Hint, key, raw)
            })?;
            ensure_non_negative_i64(SettingSource::Hint, key, bytes).map(Some)
        }
        None => Ok(None),
    }
}

/// Gets the raw `preemptible` hint value from a hints map without validating
/// that it is non-negative.
///
/// This is used to populate `task.preemptible` in WDL 1.4+ so that backends
/// ignoring the hint do not fail on negative values.
pub(crate) fn preemptible_value(inputs: &TaskInputs, hints: &Object) -> i64 {
    const DEFAULT_TASK_HINT_PREEMPTIBLE: i64 = 0;

    find_key_value(&[TASK_HINT_PREEMPTIBLE], |key| {
        inputs.hint(key).or_else(|| hints.get(key))
    })
    .and_then(|(_, v)| {
        v.coerce(None, &PrimitiveType::Integer.into())
            .ok()
            .map(|value| value.unwrap_integer())
    })
    .unwrap_or(DEFAULT_TASK_HINT_PREEMPTIBLE)
}

/// Gets the `preemptible` hint from a hints map and validates that it is
/// non-negative.
///
/// Formalized in WDL 1.4 (`openwdl/wdl#728`) and supported in earlier versions
/// for compatibility with Cromwell where backends can support preemptible
/// retries before using dedicated instances.
pub(crate) fn preemptible(inputs: &TaskInputs, hints: &Object) -> Result<i64> {
    let value = preemptible_value(inputs, hints);
    ensure_non_negative_i64(SettingSource::Hint, TASK_HINT_PREEMPTIBLE, value)
}

/// Gets the `cacheable` hint from a hints map with config fallback.
pub(crate) fn cacheable(inputs: &TaskInputs, hints: &Object, config: &EvaluationConfig) -> bool {
    find_key_value(&[TASK_HINT_CACHEABLE], |key| {
        inputs.hint(key).or_else(|| hints.get(key))
    })
    .and_then(|(_, v)| v.as_boolean())
    .unwrap_or(match config.engine.task.cache {
        CallCachingMode::Off | CallCachingMode::Explicit => false,
        CallCachingMode::On => true,
    })
}

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;

    use super::*;
    use crate::PrimitiveValue;
    use crate::Value;

    #[test]
    fn preemptible_disallows_negative_values() {
        let mut hints = IndexMap::new();
        hints.insert("preemptible".to_string(), Value::from(-3));
        let hints = Object::new(hints);
        let err = preemptible(&TaskInputs::default(), &hints)
            .expect_err("`preemptible` should reject negatives");
        assert!(
            err.to_string()
                .contains("task hint `preemptible` cannot be less than zero")
        );
        assert_eq!(preemptible_value(&TaskInputs::default(), &hints), -3);
        assert_eq!(
            preemptible_value(&TaskInputs::default(), &Object::empty()),
            0
        );
    }

    #[test]
    fn respect_inputs_over_hints() {
        let mut inputs = TaskInputs::default();
        inputs.override_hint("max_cpu", 1234);
        inputs.override_hint("max_memory", 1234);
        inputs.override_hint("preemptible", 1234);
        inputs.override_hint("cacheable", true);

        let mut hints: IndexMap<String, Value> = Default::default();
        hints.insert("max_cpu".to_string(), PrimitiveValue::from(1).into());
        hints.insert("max_memory".to_string(), PrimitiveValue::from(1).into());
        hints.insert("preemptible".to_string(), PrimitiveValue::from(1).into());
        hints.insert("cacheable".to_string(), PrimitiveValue::from(false).into());
        let hints = Object::new(hints);

        assert_eq!(max_cpu(&inputs, &hints), Some(1234.0));
        assert_eq!(max_memory(&inputs, &hints).unwrap(), Some(1234));
        assert_eq!(preemptible(&inputs, &hints).unwrap(), 1234);
        assert!(cacheable(&inputs, &hints, &Default::default()));
    }
}
