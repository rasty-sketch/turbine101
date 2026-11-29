use anchor_lang::prelude::*;
use anchor_lang::solana_program::program::invoke;
use anchor_spl::token_interface::{
    close_account, default_account_state_initialize, initialize_mint2, metadata_pointer_initialize,
    mint_close_authority_initialize, permanent_delegate_initialize,
    spl_pod::optional_keys::OptionalNonZeroPubkey, spl_token_2022,
    spl_token_metadata_interface::state::TokenMetadata, thaw_account, token_metadata_initialize,
    transfer_checked_with_fee, transfer_fee_initialize, CloseAccount,
    DefaultAccountStateInitialize, InitializeMint2, MetadataPointerInitialize,
    MintCloseAuthorityInitialize, PermanentDelegateInitialize, ThawAccount, TokenInterface,
    TokenMetadataInitialize, TransferCheckedWithFee, TransferFeeInitialize,
};
use spl_token_2022::{
    extension::{
        confidential_transfer::instruction as confidential_instruction,
        confidential_transfer_fee::instruction as confidential_fee_instruction,
        transfer_fee::TransferFeeConfig, BaseStateWithExtensions, ExtensionType,
        StateWithExtensions,
    },
    state::{AccountState, Mint as MintState},
};

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct RemittanceMintParams {
    pub decimals: u8,
    pub fee_basis_points: u16,
    pub maximum_fee: u64,
    pub name: String,
    pub symbol: String,
    pub uri: String,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct CompliantConfidentialMintParams {
    pub decimals: u8,
    pub fee_basis_points: u16,
    pub maximum_fee: u64,
    pub permanent_delegate: Pubkey,
    pub withdraw_withheld_authority_elgamal_pubkey: [u8; 32],
    pub auditor_elgamal_pubkey: Option<[u8; 32]>,
    pub name: String,
    pub symbol: String,
    pub uri: String,
}

fn rent_space_with_metadata(
    base_space: usize,
    mint: Pubkey,
    authority: Pubkey,
    name: &str,
    symbol: &str,
    uri: &str,
) -> Result<usize> {
    let update_authority =
        OptionalNonZeroPubkey::try_from(Some(authority)).map_err(ProgramError::from)?;
    let metadata = TokenMetadata {
        update_authority,
        mint,
        name: name.to_string(),
        symbol: symbol.to_string(),
        uri: uri.to_string(),
        additional_metadata: vec![],
    };
    let tlv_len = metadata.tlv_size_of()?;
    base_space
        .checked_add(tlv_len)
        .ok_or_else(|| error!(RemittanceError::FeeCalculationOverflow))
}

pub fn handle_create_remittance_mint(
    ctx: Context<CreateRemittanceMint>,
    params: RemittanceMintParams,
) -> Result<()> {
    let extensions = [
        ExtensionType::TransferFeeConfig,
        ExtensionType::MetadataPointer,
        ExtensionType::DefaultAccountState,
        ExtensionType::MintCloseAuthority,
    ];

    let space = ExtensionType::try_calculate_account_len::<MintState>(&extensions)?;
    let mint_key = ctx.accounts.mint.key();
    let authority_key = ctx.accounts.authority.key();
    let token_program_key = ctx.accounts.token_program.key();

    let rent_space = rent_space_with_metadata(
        space,
        mint_key,
        authority_key,
        &params.name,
        &params.symbol,
        &params.uri,
    )?;
    let lamports = Rent::get()?.minimum_balance(rent_space);

    anchor_lang::system_program::create_account(
        CpiContext::new(
            ctx.accounts.system_program.key(),
            anchor_lang::system_program::CreateAccount {
                from: ctx.accounts.payer.to_account_info(),
                to: ctx.accounts.mint.to_account_info(),
            },
        ),
        lamports,
        space as u64,
        &token_program_key,
    )?;

    let mint_info = ctx.accounts.mint.to_account_info();
    let program_info = ctx.accounts.token_program.to_account_info();

    transfer_fee_initialize(
        CpiContext::new(
            token_program_key,
            TransferFeeInitialize {
                token_program_id: program_info.clone(),
                mint: mint_info.clone(),
            },
        ),
        Some(&authority_key),
        Some(&authority_key),
        params.fee_basis_points,
        params.maximum_fee,
    )?;

    metadata_pointer_initialize(
        CpiContext::new(
            token_program_key,
            MetadataPointerInitialize {
                token_program_id: program_info.clone(),
                mint: mint_info.clone(),
            },
        ),
        Some(authority_key),
        Some(mint_key),
    )?;

    default_account_state_initialize(
        CpiContext::new(
            token_program_key,
            DefaultAccountStateInitialize {
                token_program_id: program_info.clone(),
                mint: mint_info.clone(),
            },
        ),
        &AccountState::Frozen,
    )?;

    mint_close_authority_initialize(
        CpiContext::new(
            token_program_key,
            MintCloseAuthorityInitialize {
                token_program_id: program_info.clone(),
                mint: mint_info.clone(),
            },
        ),
        Some(&authority_key),
    )?;

    initialize_mint2(
        CpiContext::new(
            token_program_key,
            InitializeMint2 {
                mint: mint_info.clone(),
            },
        ),
        params.decimals,
        &authority_key,
        Some(&authority_key),
    )?;

    token_metadata_initialize(
        CpiContext::new(
            token_program_key,
            TokenMetadataInitialize {
                program_id: program_info,
                metadata: mint_info.clone(),
                update_authority: ctx.accounts.authority.to_account_info(),
                mint_authority: ctx.accounts.authority.to_account_info(),
                mint: mint_info,
            },
        ),
        params.name,
        params.symbol,
        params.uri,
    )?;

    Ok(())
}

pub fn handle_remittance_transfer(ctx: Context<RemittanceTransfer>, amount: u64) -> Result<()> {
    let (decimals, fee) = {
        let mint_info = ctx.accounts.mint.to_account_info();
        let mint_data = mint_info.try_borrow_data()?;
        let mint_state = StateWithExtensions::<MintState>::unpack(&mint_data)?;
        let fee_config = mint_state.get_extension::<TransferFeeConfig>()?;
        let current_epoch = Clock::get()?.epoch;
        let expected_fee = fee_config
            .calculate_epoch_fee(current_epoch, amount)
            .ok_or_else(|| error!(RemittanceError::FeeCalculationOverflow))?;
        (mint_state.base.decimals, expected_fee)
    };

    transfer_checked_with_fee(
        CpiContext::new(
            ctx.accounts.token_program.key(),
            TransferCheckedWithFee {
                token_program_id: ctx.accounts.token_program.to_account_info(),
                source: ctx.accounts.source.to_account_info(),
                mint: ctx.accounts.mint.to_account_info(),
                destination: ctx.accounts.destination.to_account_info(),
                authority: ctx.accounts.authority.to_account_info(),
            },
        ),
        amount,
        decimals,
        fee,
    )
}

pub fn handle_thaw_kyc_account(ctx: Context<ThawKycAccount>) -> Result<()> {
    thaw_account(CpiContext::new(
        ctx.accounts.token_program.key(),
        ThawAccount {
            account: ctx.accounts.token_account.to_account_info(),
            mint: ctx.accounts.mint.to_account_info(),
            authority: ctx.accounts.freeze_authority.to_account_info(),
        },
    ))
}

pub fn handle_close_remittance_mint(ctx: Context<CloseRemittanceMint>) -> Result<()> {
    close_account(CpiContext::new(
        ctx.accounts.token_program.key(),
        CloseAccount {
            account: ctx.accounts.mint.to_account_info(),
            destination: ctx.accounts.destination.to_account_info(),
            authority: ctx.accounts.close_authority.to_account_info(),
        },
    ))
}

pub fn handle_create_compliant_confidential_mint(
    ctx: Context<CreateCompliantConfidentialMint>,
    params: CompliantConfidentialMintParams,
) -> Result<()> {
    let extensions = [
        ExtensionType::TransferFeeConfig,
        ExtensionType::MetadataPointer,
        ExtensionType::DefaultAccountState,
        ExtensionType::MintCloseAuthority,
        ExtensionType::PermanentDelegate,
        ExtensionType::ConfidentialTransferMint,
        ExtensionType::ConfidentialTransferFeeConfig,
    ];

    let space = ExtensionType::try_calculate_account_len::<MintState>(&extensions)?;
    let mint_key = ctx.accounts.mint.key();
    let authority_key = ctx.accounts.authority.key();
    let token_program_key = ctx.accounts.token_program.key();

    let rent_space = rent_space_with_metadata(
        space,
        mint_key,
        authority_key,
        &params.name,
        &params.symbol,
        &params.uri,
    )?;
    let lamports = Rent::get()?.minimum_balance(rent_space);

    anchor_lang::system_program::create_account(
        CpiContext::new(
            ctx.accounts.system_program.key(),
            anchor_lang::system_program::CreateAccount {
                from: ctx.accounts.payer.to_account_info(),
                to: ctx.accounts.mint.to_account_info(),
            },
        ),
        lamports,
        space as u64,
        &token_program_key,
    )?;

    let mint_info = ctx.accounts.mint.to_account_info();
    let program_info = ctx.accounts.token_program.to_account_info();
    let infos = [mint_info.clone(), program_info.clone()];

    transfer_fee_initialize(
        CpiContext::new(
            token_program_key,
            TransferFeeInitialize {
                token_program_id: program_info.clone(),
                mint: mint_info.clone(),
            },
        ),
        Some(&authority_key),
        Some(&authority_key),
        params.fee_basis_points,
        params.maximum_fee,
    )?;

    metadata_pointer_initialize(
        CpiContext::new(
            token_program_key,
            MetadataPointerInitialize {
                token_program_id: program_info.clone(),
                mint: mint_info.clone(),
            },
        ),
        Some(authority_key),
        Some(mint_key),
    )?;

    default_account_state_initialize(
        CpiContext::new(
            token_program_key,
            DefaultAccountStateInitialize {
                token_program_id: program_info.clone(),
                mint: mint_info.clone(),
            },
        ),
        &AccountState::Frozen,
    )?;

    mint_close_authority_initialize(
        CpiContext::new(
            token_program_key,
            MintCloseAuthorityInitialize {
                token_program_id: program_info.clone(),
                mint: mint_info.clone(),
            },
        ),
        Some(&authority_key),
    )?;

    permanent_delegate_initialize(
        CpiContext::new(
            token_program_key,
            PermanentDelegateInitialize {
                token_program_id: program_info.clone(),
                mint: mint_info.clone(),
            },
        ),
        &params.permanent_delegate,
    )?;

    invoke(
        &confidential_instruction::initialize_mint(
            &token_program_key,
            &mint_key,
            Some(authority_key),
            false,
            params.auditor_elgamal_pubkey.map(Into::into),
        )?,
        &infos,
    )?;

    invoke(
        &confidential_fee_instruction::initialize_confidential_transfer_fee_config(
            &token_program_key,
            &mint_key,
            Some(authority_key),
            &params.withdraw_withheld_authority_elgamal_pubkey.into(),
        )?,
        &infos,
    )?;

    initialize_mint2(
        CpiContext::new(
            token_program_key,
            InitializeMint2 {
                mint: mint_info.clone(),
            },
        ),
        params.decimals,
        &authority_key,
        Some(&authority_key),
    )?;

    token_metadata_initialize(
        CpiContext::new(
            token_program_key,
            TokenMetadataInitialize {
                program_id: program_info,
                metadata: mint_info.clone(),
                update_authority: ctx.accounts.authority.to_account_info(),
                mint_authority: ctx.accounts.authority.to_account_info(),
                mint: mint_info,
            },
        ),
        params.name,
        params.symbol,
        params.uri,
    )?;

    Ok(())
}

pub fn handle_approve_confidential_account(ctx: Context<ApproveConfidentialAccount>) -> Result<()> {
    let ix = confidential_instruction::approve_account(
        &ctx.accounts.token_program.key(),
        &ctx.accounts.token_account.key(),
        &ctx.accounts.mint.key(),
        &ctx.accounts.authority.key(),
        &[],
    )?;
    invoke(
        &ix,
        &[
            ctx.accounts.token_account.to_account_info(),
            ctx.accounts.mint.to_account_info(),
            ctx.accounts.authority.to_account_info(),
            ctx.accounts.token_program.to_account_info(),
        ],
    )?;
    Ok(())
}

#[derive(Accounts)]
pub struct CreateRemittanceMint<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,

    /// CHECK: allocated and initialized in handler
    #[account(mut, signer)]
    pub mint: UncheckedAccount<'info>,

    pub authority: Signer<'info>,
    pub token_program: Interface<'info, TokenInterface>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct RemittanceTransfer<'info> {
    /// CHECK: validated by token_program
    #[account(mut, owner = token_program.key())]
    pub source: UncheckedAccount<'info>,

    /// CHECK: unpacked via StateWithExtensions and validated by token_program
    #[account(owner = token_program.key())]
    pub mint: UncheckedAccount<'info>,

    /// CHECK: validated by token_program
    #[account(mut, owner = token_program.key())]
    pub destination: UncheckedAccount<'info>,

    pub authority: Signer<'info>,
    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
pub struct ThawKycAccount<'info> {
    /// CHECK: validated by token_program
    #[account(mut, owner = token_program.key())]
    pub token_account: UncheckedAccount<'info>,

    /// CHECK: validated by token_program
    #[account(owner = token_program.key())]
    pub mint: UncheckedAccount<'info>,

    pub freeze_authority: Signer<'info>,
    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
pub struct CloseRemittanceMint<'info> {
    /// CHECK: validated by token_program
    #[account(mut, owner = token_program.key())]
    pub mint: UncheckedAccount<'info>,

    /// CHECK: receives closed account lamports
    #[account(mut)]
    pub destination: UncheckedAccount<'info>,

    pub close_authority: Signer<'info>,
    pub token_program: Interface<'info, TokenInterface>,
}

#[derive(Accounts)]
pub struct CreateCompliantConfidentialMint<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,

    /// CHECK: allocated and initialized in handler
    #[account(mut, signer)]
    pub mint: UncheckedAccount<'info>,

    pub authority: Signer<'info>,
    pub token_program: Interface<'info, TokenInterface>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct ApproveConfidentialAccount<'info> {
    /// CHECK: validated by token_program
    #[account(mut, owner = token_program.key())]
    pub token_account: UncheckedAccount<'info>,

    /// CHECK: validated by token_program
    #[account(owner = token_program.key())]
    pub mint: UncheckedAccount<'info>,

    pub authority: Signer<'info>,
    pub token_program: Interface<'info, TokenInterface>,
}

#[error_code]
pub enum RemittanceError {
    #[msg("Fee calculation overflow")]
    FeeCalculationOverflow,
}
