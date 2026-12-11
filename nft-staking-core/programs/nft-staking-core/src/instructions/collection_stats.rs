use anchor_lang::prelude::*;
use mpl_core::{
    fetch_collection_plugin,
    instructions::{AddCollectionPluginV1CpiBuilder, UpdateCollectionPluginV1CpiBuilder},
    types::{Attribute, Attributes, Plugin, PluginType},
};

use crate::errors::StakingError;

pub(super) const TOTAL_STAKED: &str = "total_staked";
pub(super) const STAKE_COUNTED: &str = "stake_counted";

pub(super) fn change_total_staked<'info>(
    collection: &AccountInfo<'info>,
    payer: &AccountInfo<'info>,
    authority: &AccountInfo<'info>,
    core_program: &AccountInfo<'info>,
    system_program: &AccountInfo<'info>,
    signer_seeds: &[&[u8]],
    increment: bool,
) -> Result<()> {
    let attributes = fetch_collection_plugin::<Attributes>(collection, PluginType::Attributes);
    let has_plugin = attributes.is_ok();
    let mut attribute_list = attributes
        .map(|(_, attributes, _)| attributes.attribute_list)
        .unwrap_or_default();

    if let Some(counter) = attribute_list
        .iter_mut()
        .find(|attribute| attribute.key == TOTAL_STAKED)
    {
        let count = counter
            .value
            .parse::<u64>()
            .map_err(|_| StakingError::InvalidStakedCount)?;
        let count = if increment {
            count.checked_add(1)
        } else {
            count.checked_sub(1)
        };
        counter.value = count.ok_or(StakingError::InvalidStakedCount)?.to_string();
    } else {
        require!(increment, StakingError::InvalidStakedCount);
        attribute_list.push(Attribute {
            key: TOTAL_STAKED.to_string(),
            value: "1".to_string(),
        });
    }

    let plugin = Plugin::Attributes(Attributes { attribute_list });
    if has_plugin {
        UpdateCollectionPluginV1CpiBuilder::new(core_program)
            .collection(collection)
            .payer(payer)
            .authority(Some(authority))
            .system_program(system_program)
            .plugin(plugin)
            .invoke_signed(&[signer_seeds])?;
    } else {
        AddCollectionPluginV1CpiBuilder::new(core_program)
            .collection(collection)
            .payer(payer)
            .authority(Some(authority))
            .system_program(system_program)
            .plugin(plugin)
            .invoke_signed(&[signer_seeds])?;
    }
    Ok(())
}
