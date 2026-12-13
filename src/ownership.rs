//! Require positive evidence that declared legacy systemd owners cannot start.
use crate::{
    config::{Backend, Config},
    discovery,
};

pub fn masked(unit: &str) -> Result<(), String> {
    let output = discovery::run(
        Backend::Systemd,
        &["show", "--property=Id,LoadState,ActiveState", "--", unit],
    )?;
    if !inactive_mask(unit, &output) {
        return Err("competing unit must be masked and inactive".into());
    }
    Ok(())
}

fn inactive_mask(unit: &str, output: &str) -> bool {
    let mut fields: Vec<_> = output.lines().collect();
    fields.sort_unstable();
    fields
        == [
            "ActiveState=inactive",
            &format!("Id={unit}"),
            "LoadState=masked",
        ]
}

pub fn check(config: &Config) -> Result<(), String> {
    for unit in &config.conflict_units {
        masked(unit).map_err(|e| format!("{unit}: {e}, refusing control"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inactive_alone_or_an_alias_cannot_authorize_control() {
        let good = "Id=old.service\nLoadState=masked\nActiveState=inactive\n";
        assert!(inactive_mask("old.service", good));
        for bad in [
            good.replace("old", "other"),
            good.replace("masked", "loaded"),
            good.replace("masked", "not-found"),
            good.replace("inactive", "active"),
            good.replace("inactive", "failed"),
            format!("{good}ActiveState=active"),
            String::new(),
        ] {
            assert!(!inactive_mask("old.service", &bad));
        }
    }
}
