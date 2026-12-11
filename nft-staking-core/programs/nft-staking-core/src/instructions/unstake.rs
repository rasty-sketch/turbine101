use anchor_lang::prelude::*;
use anchor_spl::{
    associated_token::AssociatedToken,
    token_interface::{mint_to_checked, Mint, MintToChecked, TokenAccount, TokenInterface},
};
use mpl_core::{
    accounts::{BaseAssetV1, BaseCollectionV1},
    fetch_asset_plugin,
    instructions::{
        AddPluginV1CpiBuilder, ApprovePluginAuthorityV1CpiBuilder, BurnV1CpiBuilder,
        RevokePluginAuthorityV1CpiBuilder, UpdatePluginV1CpiBuilder,
    },
    types::{
        Attribute, Attributes, BurnDelegate, FreezeDelegate, Plugin, PluginAuthority, PluginType,
        UpdateAuthority,
    },
    ID as MPL_CORE_ID,
};

use super::collection_stats::{change_total_staked, STAKE_COUNTED};
use crate::{errors::StakingError, state::Config};

pub(super) const LAST_CLAIMED_AT: &str = "last_claimed_at";
const SECONDS_PER_DAY: i64 = 86_400;
const BURN_BONUS_DAYS: u64 = 100;

#[derive(Accounts)]
pub struct Unstake<'info> {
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
    #[account(
        mut,
        seeds = [b"rewards", config.key().as_ref()],
        bump = config.rewards_bump
    )]
    pub rewards_mint: InterfaceAccount<'info, Mint>,
    #[account(
        init_if_needed,
        payer = user,
        associated_token::mint = rewards_mint,
        associated_token::authority = user,
        associated_token::token_program = token_program,
    )]
    pub user_rewards_ata: InterfaceAccount<'info, TokenAccount>,
    /// CHECK: Asset owner, collection, and staking plugins are checked in active_stake.
    #[account(mut, owner = MPL_CORE_ID)]
    pub nft: UncheckedAccount<'info>,
    /// CHECK: Collection update authority is checked in active_stake.
    #[account(mut, owner = MPL_CORE_ID)]
    pub collection: UncheckedAccount<'info>,
    /// CHECK: This is the ID of the Metaplex Core program.
    #[account(address = MPL_CORE_ID)]
    pub mpl_core_program: UncheckedAccount<'info>,
    pub system_program: Program<'info, System>,
    pub token_program: Interface<'info, TokenInterface>,
    pub associated_token_program: Program<'info, AssociatedToken>,
}

struct ActiveStake {
    attributes: Attributes,
    staked_days: u64,
    unpaid_days: u64,
    paid_through: i64,
    counted: bool,
}

impl<'info> Unstake<'info> {
    pub fn unstake(&self, bumps: &UnstakeBumps) -> Result<()> {
        let mut stake = self.active_stake()?;
        require!(
            stake.staked_days >= u64::from(self.config.freeze_period).max(1),
            StakingError::FreezePeriodNotElapsed
        );
        let collection = self.collection.key();
        let seeds = &[
            b"update_authority",
            collection.as_ref(),
            &[bumps.update_authority][..],
        ];

        stake
            .attributes
            .attribute_list
            .retain(|attribute| !matches!(attribute.key.as_str(), LAST_CLAIMED_AT | STAKE_COUNTED));
        for attribute in &mut stake.attributes.attribute_list {
            match attribute.key.as_str() {
                "staked" => attribute.value = "false".to_string(),
                "staked_at" => attribute.value = "0".to_string(),
                _ => {}
            }
        }
        self.update_asset_plugin(Plugin::Attributes(stake.attributes), seeds)?;
        self.update_asset_plugin(
            Plugin::FreezeDelegate(FreezeDelegate { frozen: false }),
            seeds,
        )?;
        self.finish_stake(stake.counted, seeds)?;
        self.mint_rewards(self.reward_amount(stake.unpaid_days)?)
    }

    pub fn claim_rewards(&self, bumps: &UnstakeBumps) -> Result<()> {
        let mut stake = self.active_stake()?;
        let amount = self.reward_amount(stake.unpaid_days)?;
        require!(amount > 0, StakingError::NoRewards);
        let collection = self.collection.key();
        let seeds = &[
            b"update_authority",
            collection.as_ref(),
            &[bumps.update_authority][..],
        ];

        stake
            .attributes
            .attribute_list
            .retain(|attribute| attribute.key != LAST_CLAIMED_AT);
        stake.attributes.attribute_list.push(Attribute {
            key: LAST_CLAIMED_AT.to_string(),
            value: stake.paid_through.to_string(),
        });
        self.update_asset_plugin(Plugin::Attributes(stake.attributes), seeds)?;
        self.mint_rewards(amount)
    }

    pub fn burn_staked_nft(&self, bumps: &UnstakeBumps) -> Result<()> {
        let stake = self.active_stake()?;
        let amount = self.reward_amount(stake.unpaid_days + BURN_BONUS_DAYS)?;
        let collection = self.collection.key();
        let seeds = &[
            b"update_authority",
            collection.as_ref(),
            &[bumps.update_authority][..],
        ];
        let authority = PluginAuthority::Address {
            address: self.update_authority.key(),
        };
        let core_program = self.mpl_core_program.to_account_info();
        let asset = self.nft.to_account_info();
        let collection = self.collection.to_account_info();
        let user = self.user.to_account_info();
        let system_program = self.system_program.to_account_info();

        self.update_asset_plugin(
            Plugin::FreezeDelegate(FreezeDelegate { frozen: false }),
            seeds,
        )?;
        match fetch_asset_plugin::<BurnDelegate>(&asset, PluginType::BurnDelegate) {
            Ok((current_authority, _, _)) if current_authority == authority => {}
            Ok((current_authority, _, _)) => {
                if current_authority != PluginAuthority::Owner {
                    RevokePluginAuthorityV1CpiBuilder::new(&core_program)
                        .asset(&asset)
                        .collection(Some(&collection))
                        .payer(&user)
                        .system_program(&system_program)
                        .plugin_type(PluginType::BurnDelegate)
                        .invoke()?;
                }
                ApprovePluginAuthorityV1CpiBuilder::new(&core_program)
                    .asset(&asset)
                    .collection(Some(&collection))
                    .payer(&user)
                    .system_program(&system_program)
                    .plugin_type(PluginType::BurnDelegate)
                    .new_authority(authority)
                    .invoke()?;
            }
            Err(_) => {
                AddPluginV1CpiBuilder::new(&core_program)
                    .asset(&asset)
                    .collection(Some(&collection))
                    .payer(&user)
                    .system_program(&system_program)
                    .plugin(Plugin::BurnDelegate(BurnDelegate {}))
                    .init_authority(authority)
                    .invoke()?;
            }
        }

        BurnV1CpiBuilder::new(&core_program)
            .asset(&asset)
            .collection(Some(&collection))
            .payer(&user)
            .authority(Some(&self.update_authority.to_account_info()))
            .system_program(Some(&system_program))
            .invoke_signed(&[seeds])?;
        self.finish_stake(stake.counted, seeds)?;
        self.mint_rewards(amount)
    }

    fn active_stake(&self) -> Result<ActiveStake> {
        let nft = self.nft.to_account_info();
        let asset = BaseAssetV1::try_from(&nft).map_err(|_| StakingError::NotStaked)?;
        require_keys_eq!(asset.owner, self.user.key(), StakingError::InvalidOwner);
        require!(
            asset.update_authority == UpdateAuthority::Collection(self.collection.key()),
            StakingError::InvalidAuthority
        );
        let collection = BaseCollectionV1::try_from(&self.collection.to_account_info())?;
        require_keys_eq!(
            collection.update_authority,
            self.update_authority.key(),
            StakingError::InvalidAuthority
        );

        let (_, attributes, _) = fetch_asset_plugin::<Attributes>(&nft, PluginType::Attributes)
            .map_err(|_| StakingError::NotStaked)?;
        let (_, freeze, _) = fetch_asset_plugin::<FreezeDelegate>(&nft, PluginType::FreezeDelegate)
            .map_err(|_| StakingError::NotStaked)?;
        let attribute = |key| {
            attributes
                .attribute_list
                .iter()
                .find(|attribute| attribute.key == key)
                .map(|attribute| attribute.value.as_str())
        };
        require!(
            attribute("staked") == Some("true") && freeze.frozen,
            StakingError::NotStaked
        );

        let staked_at = attribute("staked_at")
            .ok_or(StakingError::InvalidTimestamp)?
            .parse::<i64>()
            .map_err(|_| StakingError::InvalidTimestamp)?;
        let last_claimed_at = attribute(LAST_CLAIMED_AT)
            .map(str::parse::<i64>)
            .transpose()
            .map_err(|_| StakingError::InvalidTimestamp)?
            .unwrap_or(staked_at);
        let now = Clock::get()?.unix_timestamp;
        require!(
            staked_at >= 0 && (staked_at..=now).contains(&last_claimed_at),
            StakingError::InvalidTimestamp
        );
        let unpaid_days = (now - last_claimed_at) / SECONDS_PER_DAY;
        let counted = attribute(STAKE_COUNTED) == Some("true");
        Ok(ActiveStake {
            attributes,
            staked_days: ((now - staked_at) / SECONDS_PER_DAY) as u64,
            unpaid_days: unpaid_days as u64,
            paid_through: last_claimed_at + unpaid_days * SECONDS_PER_DAY,
            counted,
        })
    }

    fn update_asset_plugin(&self, plugin: Plugin, seeds: &[&[u8]]) -> Result<()> {
        UpdatePluginV1CpiBuilder::new(&self.mpl_core_program.to_account_info())
            .asset(&self.nft.to_account_info())
            .collection(Some(&self.collection.to_account_info()))
            .payer(&self.user.to_account_info())
            .authority(Some(&self.update_authority.to_account_info()))
            .system_program(&self.system_program.to_account_info())
            .plugin(plugin)
            .invoke_signed(&[seeds])?;
        Ok(())
    }

    fn finish_stake(&self, counted: bool, seeds: &[&[u8]]) -> Result<()> {
        // Stakes created before the collection counter can still exit.
        if counted {
            change_total_staked(
                &self.collection.to_account_info(),
                &self.user.to_account_info(),
                &self.update_authority.to_account_info(),
                &self.mpl_core_program.to_account_info(),
                &self.system_program.to_account_info(),
                seeds,
                false,
            )?;
        }
        Ok(())
    }

    fn reward_amount(&self, days: u64) -> Result<u64> {
        days.checked_mul(u64::from(self.config.points_per_stake))
            .ok_or_else(|| StakingError::Overflow.into())
    }

    fn mint_rewards(&self, amount: u64) -> Result<()> {
        let collection = self.collection.key();
        let seeds = &[
            b"config",
            collection.as_ref(),
            &[self.config.config_bump][..],
        ];
        mint_to_checked(
            CpiContext::new_with_signer(
                self.token_program.to_account_info(),
                MintToChecked {
                    mint: self.rewards_mint.to_account_info(),
                    to: self.user_rewards_ata.to_account_info(),
                    authority: self.config.to_account_info(),
                },
                &[seeds],
            ),
            amount,
            self.rewards_mint.decimals,
        )
    }
}
