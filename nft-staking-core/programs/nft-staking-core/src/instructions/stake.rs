use super::collection_stats::{change_total_staked, STAKE_COUNTED};
use super::unstake::LAST_CLAIMED_AT;
use crate::errors::StakingError;
use crate::state::Config;
use anchor_lang::prelude::*;
use mpl_core::{
    accounts::{BaseAssetV1, BaseCollectionV1},
    fetch_plugin,
    instructions::{AddPluginV1CpiBuilder, UpdatePluginV1CpiBuilder},
    types::{
        Attribute, Attributes, FreezeDelegate, Plugin, PluginAuthority, PluginType, UpdateAuthority,
    },
    ID as MPL_CORE_ID,
};

#[derive(Accounts)]
pub struct Stake<'info> {
    #[account(mut)]
    pub user: Signer<'info>,
    /// CHECK: PDA Update authority
    #[account(
        seeds = [b"update_authority", collection.key().as_ref()],
        bump
    )]
    pub update_authority: UncheckedAccount<'info>,
    #[account(
        seeds = [b"config", collection.key().as_ref()],
        bump = config.config_bump
    )]
    pub config: Account<'info, Config>,
    /// CHECK: NFT account will be checked by the mpl core program
    #[account(mut, owner = MPL_CORE_ID)]
    pub nft: UncheckedAccount<'info>,
    /// CHECK: Collection account will be checked by the mpl core program
    #[account(mut, owner = MPL_CORE_ID)]
    pub collection: UncheckedAccount<'info>,
    /// CHECK: This is the ID of the Metaplex Core program
    #[account(address = MPL_CORE_ID)]
    pub mpl_core_program: UncheckedAccount<'info>,
    pub system_program: Program<'info, System>,
}
impl<'info> Stake<'info> {
    pub fn stake(&mut self, bumps: &StakeBumps) -> Result<()> {
        // Verify NFT owner and update authority
        let base_asset = BaseAssetV1::try_from(&self.nft.to_account_info())?;
        require!(
            base_asset.owner == self.user.key(),
            StakingError::InvalidOwner
        );
        require!(
            base_asset.update_authority == UpdateAuthority::Collection(self.collection.key()),
            StakingError::InvalidAuthority
        );
        let base_collection = BaseCollectionV1::try_from(&self.collection.to_account_info())?;
        require!(
            base_collection.update_authority == self.update_authority.key(),
            StakingError::InvalidAuthority
        );

        // Signer seeds for the update authority
        let collection_key = self.collection.key();
        let signer_seeds = &[
            b"update_authority",
            collection_key.as_ref(),
            &[bumps.update_authority],
        ];

        // Get the current time
        let current_time = Clock::get()?.unix_timestamp;

        let attributes = fetch_plugin::<BaseAssetV1, Attributes>(
            &self.nft.to_account_info(),
            PluginType::Attributes,
        );
        let has_plugin = attributes.is_ok();
        let mut attribute_list = attributes
            .map(|(_, attributes, _)| attributes.attribute_list)
            .unwrap_or_default();
        require!(
            attribute_list
                .iter()
                .all(|attribute| attribute.key != "staked" || attribute.value == "false"),
            StakingError::AlreadyStaked
        );
        attribute_list.retain(|attribute| {
            !matches!(
                attribute.key.as_str(),
                "staked" | "staked_at" | LAST_CLAIMED_AT | STAKE_COUNTED
            )
        });
        attribute_list.extend([
            Attribute {
                key: "staked".to_string(),
                value: "true".to_string(),
            },
            Attribute {
                key: "staked_at".to_string(),
                value: current_time.to_string(),
            },
            Attribute {
                key: STAKE_COUNTED.to_string(),
                value: "true".to_string(),
            },
        ]);
        let plugin = Plugin::Attributes(Attributes { attribute_list });
        if has_plugin {
            UpdatePluginV1CpiBuilder::new(&self.mpl_core_program.to_account_info())
                .asset(&self.nft.to_account_info())
                .collection(Some(&self.collection.to_account_info()))
                .payer(&self.user.to_account_info())
                .authority(Some(&self.update_authority.to_account_info()))
                .system_program(&self.system_program.to_account_info())
                .plugin(plugin)
                .invoke_signed(&[signer_seeds])?;
        } else {
            AddPluginV1CpiBuilder::new(&self.mpl_core_program.to_account_info())
                .asset(&self.nft.to_account_info())
                .collection(Some(&self.collection.to_account_info()))
                .payer(&self.user.to_account_info())
                .authority(Some(&self.update_authority.to_account_info()))
                .system_program(&self.system_program.to_account_info())
                .plugin(plugin)
                .init_authority(PluginAuthority::UpdateAuthority)
                .invoke_signed(&[signer_seeds])?;
        }

        // Freeze the NFT (check if FreezeDelegate already exists from a previous stake)
        match fetch_plugin::<BaseAssetV1, FreezeDelegate>(
            &self.nft.to_account_info(),
            PluginType::FreezeDelegate,
        ) {
            Err(_) => {
                // First time staking — add FreezeDelegate plugin
                AddPluginV1CpiBuilder::new(&self.mpl_core_program.to_account_info())
                    .asset(&self.nft.to_account_info())
                    .collection(Some(&self.collection.to_account_info()))
                    .payer(&self.user.to_account_info())
                    .authority(Some(&self.user.to_account_info()))
                    .system_program(&self.system_program.to_account_info())
                    .plugin(Plugin::FreezeDelegate(FreezeDelegate { frozen: true }))
                    .init_authority(PluginAuthority::UpdateAuthority)
                    .invoke()?;
            }
            Ok(_) => {
                // Re-staking — FreezeDelegate exists from a previous unstake, just re-freeze
                UpdatePluginV1CpiBuilder::new(&self.mpl_core_program.to_account_info())
                    .asset(&self.nft.to_account_info())
                    .collection(Some(&self.collection.to_account_info()))
                    .payer(&self.user.to_account_info())
                    .authority(Some(&self.update_authority.to_account_info()))
                    .system_program(&self.system_program.to_account_info())
                    .plugin(Plugin::FreezeDelegate(FreezeDelegate { frozen: true }))
                    .invoke_signed(&[signer_seeds])?;
            }
        }

        change_total_staked(
            &self.collection.to_account_info(),
            &self.user.to_account_info(),
            &self.update_authority.to_account_info(),
            &self.mpl_core_program.to_account_info(),
            &self.system_program.to_account_info(),
            signer_seeds,
            true,
        )
    }
}
