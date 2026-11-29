use anchor_lang::{
    prelude::{Clock, Pubkey},
    solana_program::{instruction::Instruction, system_program},
    InstructionData, ToAccountMetas,
};
use anchor_spl::{
    associated_token::{
        get_associated_token_address_with_program_id,
        spl_associated_token_account::instruction::create_associated_token_account,
    },
    token_interface::{
        spl_token_2022::{
            extension::{
                BaseStateWithExtensions as AnchorBaseStateWithExtensions,
                StateWithExtensions as AnchorStateWithExtensions,
            },
            state::Mint as AnchorMintState,
        },
        spl_token_metadata_interface::state::TokenMetadata,
    },
};
use litesvm::LiteSVM;
use proofext::instruction::ProofLocation;
use proofgen::{
    transfer_with_fee::transfer_with_fee_split_proof_data, withdraw::withdraw_proof_data,
};
use solana_compute_budget_interface::ComputeBudgetInstruction;
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;
use std::num::NonZeroI8;
use t22::{accounts, instruction, CompliantConfidentialMintParams, RemittanceMintParams, ID};
use t22new::{
    extension::{
        confidential_transfer::{
            instruction as ct_ix, ConfidentialTransferAccount, ConfidentialTransferMint,
        },
        confidential_transfer_fee::{ConfidentialTransferFeeAmount, ConfidentialTransferFeeConfig},
        default_account_state::DefaultAccountState,
        metadata_pointer::MetadataPointer,
        mint_close_authority::MintCloseAuthority,
        permanent_delegate::PermanentDelegate,
        transfer_fee::{instruction::set_transfer_fee, TransferFeeAmount, TransferFeeConfig},
        BaseStateWithExtensions, ExtensionType, StateWithExtensions,
    },
    instruction::{mint_to, reallocate},
    state::{Account as TokenAccountState, AccountState, Mint as MintState},
};
use zk::{
    encryption::{
        auth_encryption::{AeCiphertext, AeKey},
        derivation::derive_confidential_keys,
        elgamal::{ElGamalCiphertext, ElGamalKeypair, ElGamalPubkey},
    },
    zk_elgamal_proof_program::pubkey_validity::build_pubkey_validity_proof_data,
};
use zkif::{
    instruction::{close_context_state, ContextStateInfo, ProofInstruction},
    proof_data::ZkProofData,
    state::ProofContextState,
};

const TOKEN_2022_PROGRAM_ID: Pubkey = anchor_spl::token_interface::spl_token_2022::ID;
const ZK_PROGRAM_ID: Pubkey = zkif::ID;
const DECIMALS: u8 = 6;
const FEE_BPS: u16 = 150;
const MAX_FEE: u64 = 50_000;

struct ConfidentialHolder {
    ata: Pubkey,
    elgamal: ElGamalKeypair,
    aes: AeKey,
}

fn setup() -> (LiteSVM, Keypair) {
    let mut svm = LiteSVM::new();
    let issuer = Keypair::new();
    svm.airdrop(&issuer.pubkey(), 100_000_000_000).unwrap();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/deploy/t22.so");
    svm.add_program_from_file(ID, path).unwrap();
    (svm, issuer)
}

fn send(svm: &mut LiteSVM, fee_payer: &Keypair, ixs: &[Instruction], extra_signers: &[&Keypair]) {
    let mut signers = vec![fee_payer];
    signers.extend_from_slice(extra_signers);
    let bh = svm.latest_blockhash();
    let mut tx = Transaction::new_unsigned(Message::new(ixs, Some(&fee_payer.pubkey())));
    tx.try_sign(&signers, bh).unwrap();
    if let Err(err) = svm.send_transaction(tx) {
        panic!("tx failed:\n{err:#?}");
    }
}

fn send_expect_err(
    svm: &mut LiteSVM,
    fee_payer: &Keypair,
    ixs: &[Instruction],
    extra_signers: &[&Keypair],
) -> String {
    let mut signers = vec![fee_payer];
    signers.extend_from_slice(extra_signers);
    let bh = svm.latest_blockhash();
    let mut tx = Transaction::new_unsigned(Message::new(ixs, Some(&fee_payer.pubkey())));
    tx.try_sign(&signers, bh).unwrap();
    let res = svm.send_transaction(tx);
    svm.expire_blockhash();
    match res {
        Ok(_) => panic!("expected transaction failure, got success"),
        Err(err) => err.meta.logs.join("\n"),
    }
}

fn create_v1_mint(svm: &mut LiteSVM, issuer: &Keypair, fee_bps: u16, max_fee: u64) -> Keypair {
    let mint = Keypair::new();
    let ix = Instruction {
        program_id: ID,
        accounts: accounts::CreateRemittanceMint {
            payer: issuer.pubkey(),
            mint: mint.pubkey(),
            authority: issuer.pubkey(),
            token_program: TOKEN_2022_PROGRAM_ID,
            system_program: system_program::ID,
        }
        .to_account_metas(None),
        data: instruction::CreateRemittanceMint {
            params: RemittanceMintParams {
                decimals: DECIMALS,
                fee_basis_points: fee_bps,
                maximum_fee: max_fee,
                name: "Remit USD".to_string(),
                symbol: "RUSD".to_string(),
                uri: "https://example.com/rusd.json".to_string(),
            },
        }
        .data(),
    };
    send(svm, issuer, &[ix], &[&mint]);
    mint
}

fn create_v2_mint(
    svm: &mut LiteSVM,
    issuer: &Keypair,
    permanent_delegate: Pubkey,
) -> (Keypair, ElGamalKeypair) {
    let mint = Keypair::new();
    let (fee_elgamal, _) = derive_confidential_keys(issuer, b"fee-authority").unwrap();
    let fee_elgamal_pubkey: [u8; 32] = fee_elgamal.pubkey().into();

    let ix = Instruction {
        program_id: ID,
        accounts: accounts::CreateCompliantConfidentialMint {
            payer: issuer.pubkey(),
            mint: mint.pubkey(),
            authority: issuer.pubkey(),
            token_program: TOKEN_2022_PROGRAM_ID,
            system_program: system_program::ID,
        }
        .to_account_metas(None),
        data: instruction::CreateCompliantConfidentialMint {
            params: CompliantConfidentialMintParams {
                decimals: DECIMALS,
                fee_basis_points: FEE_BPS,
                maximum_fee: MAX_FEE,
                permanent_delegate,
                withdraw_withheld_authority_elgamal_pubkey: fee_elgamal_pubkey,
                auditor_elgamal_pubkey: None,
                name: "Remit USD v2".to_string(),
                symbol: "RUSD".to_string(),
                uri: "https://example.com/rusd-v2.json".to_string(),
            },
        }
        .data(),
    };
    send(svm, issuer, &[ix], &[&mint]);
    (mint, fee_elgamal)
}

fn create_ata_by_relayer(
    svm: &mut LiteSVM,
    relayer: &Keypair,
    owner: &Pubkey,
    mint: &Pubkey,
) -> Pubkey {
    let ata = get_associated_token_address_with_program_id(owner, mint, &TOKEN_2022_PROGRAM_ID);
    let ix =
        create_associated_token_account(&relayer.pubkey(), owner, mint, &TOKEN_2022_PROGRAM_ID);
    send(svm, relayer, &[ix], &[]);
    ata
}

fn thaw_account_kyc(svm: &mut LiteSVM, issuer: &Keypair, mint: &Pubkey, token_account: &Pubkey) {
    let ix = Instruction {
        program_id: ID,
        accounts: accounts::ThawKycAccount {
            token_account: *token_account,
            mint: *mint,
            freeze_authority: issuer.pubkey(),
            token_program: TOKEN_2022_PROGRAM_ID,
        }
        .to_account_metas(None),
        data: instruction::ThawKycAccount {}.data(),
    };
    send(svm, issuer, &[ix], &[]);
}

fn configure_owner_confidential(
    svm: &mut LiteSVM,
    owner: &Keypair,
    mint: &Pubkey,
    ata: Pubkey,
) -> ConfidentialHolder {
    let realloc_ix = reallocate(
        &TOKEN_2022_PROGRAM_ID,
        &ata,
        &owner.pubkey(),
        &owner.pubkey(),
        &[],
        &[
            ExtensionType::ConfidentialTransferAccount,
            ExtensionType::ConfidentialTransferFeeAmount,
        ],
    )
    .unwrap();

    let (elgamal, aes) = derive_confidential_keys(owner, b"").unwrap();
    let proof = build_pubkey_validity_proof_data(&elgamal).unwrap();
    let mut ixs = vec![realloc_ix];
    ixs.extend(
        ct_ix::configure_account(
            &TOKEN_2022_PROGRAM_ID,
            &ata,
            mint,
            &aes.encrypt(0).into(),
            65_536,
            &owner.pubkey(),
            &[],
            ProofLocation::InstructionOffset(NonZeroI8::new(1).unwrap(), &proof),
        )
        .unwrap(),
    );
    send(svm, owner, &ixs, &[]);

    ConfidentialHolder { ata, elgamal, aes }
}

fn approve_confidential(svm: &mut LiteSVM, issuer: &Keypair, mint: &Pubkey, ata: &Pubkey) {
    let ix = Instruction {
        program_id: ID,
        accounts: accounts::ApproveConfidentialAccount {
            token_account: *ata,
            mint: *mint,
            authority: issuer.pubkey(),
            token_program: TOKEN_2022_PROGRAM_ID,
        }
        .to_account_metas(None),
        data: instruction::ApproveConfidentialAccount {}.data(),
    };
    send(svm, issuer, &[ix], &[]);
}

fn read_ct(svm: &LiteSVM, ata: &Pubkey) -> ConfidentialTransferAccount {
    let acct = svm.get_account(ata).unwrap();
    let state = StateWithExtensions::<TokenAccountState>::unpack(&acct.data).unwrap();
    *state
        .get_extension::<ConfidentialTransferAccount>()
        .unwrap()
}

fn decrypt_available(ct: &ConfidentialTransferAccount, elgamal: &ElGamalKeypair) -> u64 {
    let c: ElGamalCiphertext = ct.available_balance.try_into().unwrap();
    elgamal.secret().decrypt_u32(&c).unwrap()
}

fn decrypt_pending(ct: &ConfidentialTransferAccount, elgamal: &ElGamalKeypair) -> u64 {
    let lo: ElGamalCiphertext = ct.pending_balance_lo.try_into().unwrap();
    let hi: ElGamalCiphertext = ct.pending_balance_hi.try_into().unwrap();
    let lo_val = elgamal.secret().decrypt_u32(&lo).unwrap();
    let hi_val = elgamal.secret().decrypt_u32(&hi).unwrap();
    lo_val + (hi_val << 16)
}

fn apply_pending(svm: &mut LiteSVM, holder: &ConfidentialHolder, owner: &Keypair) {
    let ct = read_ct(svm, &holder.ata);
    let counter: u64 = ct.pending_balance_credit_counter.into();
    let next_available =
        decrypt_available(&ct, &holder.elgamal) + decrypt_pending(&ct, &holder.elgamal);
    let new_decryptable: [u8; 36] = holder.aes.encrypt(next_available).to_bytes();

    let ix = Instruction {
        program_id: ID,
        accounts: accounts::ApplyPendingBalance {
            token_account: holder.ata,
            authority: owner.pubkey(),
            token_program: TOKEN_2022_PROGRAM_ID,
        }
        .to_account_metas(None),
        data: instruction::ApplyPendingBalance {
            expected_pending_balance_credit_counter: counter,
            new_decryptable_available_balance: new_decryptable,
        }
        .data(),
    };
    send(svm, owner, &[ix], &[]);
}

fn stage_proof<T, U>(
    svm: &mut LiteSVM,
    payer: &Keypair,
    kind: ProofInstruction,
    proof: &T,
) -> Pubkey
where
    T: bytemuck::Pod + ZkProofData<U>,
    U: bytemuck::Pod,
{
    let context_len = std::mem::size_of::<ProofContextState<U>>();
    let context = Keypair::new();
    let lamports = svm.minimum_balance_for_rent_exemption(context_len);
    send(
        svm,
        payer,
        &[solana_system_interface::instruction::create_account(
            &payer.pubkey(),
            &context.pubkey(),
            lamports,
            context_len as u64,
            &ZK_PROGRAM_ID,
        )],
        &[&context],
    );
    let verify_ix = kind.encode_verify_proof(
        Some(ContextStateInfo {
            context_state_account: &context.pubkey(),
            context_state_authority: &payer.pubkey(),
        }),
        proof,
    );
    send(
        svm,
        payer,
        &[
            ComputeBudgetInstruction::set_compute_unit_limit(500_000),
            verify_ix,
        ],
        &[],
    );
    context.pubkey()
}

fn close_contexts(svm: &mut LiteSVM, payer: &Keypair, contexts: &[Pubkey]) {
    let ixs: Vec<Instruction> = contexts
        .iter()
        .map(|c| {
            close_context_state(
                ContextStateInfo {
                    context_state_account: c,
                    context_state_authority: &payer.pubkey(),
                },
                &payer.pubkey(),
            )
        })
        .collect();
    send(svm, payer, &ixs, &[]);
}

#[test]
fn v1_mint_stacks_extensions_metadata_and_can_close() {
    let (mut svm, issuer) = setup();
    let mint = create_v1_mint(&mut svm, &issuer, FEE_BPS, MAX_FEE);

    let acct = svm.get_account(&mint.pubkey()).unwrap();
    let state = StateWithExtensions::<MintState>::unpack(&acct.data).unwrap();
    let ext_types = state.get_extension_types().unwrap();

    assert!(ext_types.contains(&ExtensionType::TransferFeeConfig));
    assert!(ext_types.contains(&ExtensionType::MetadataPointer));
    assert!(ext_types.contains(&ExtensionType::DefaultAccountState));
    assert!(ext_types.contains(&ExtensionType::MintCloseAuthority));
    assert!(ext_types.contains(&ExtensionType::TokenMetadata));

    let fee_cfg = state.get_extension::<TransferFeeConfig>().unwrap();
    assert_eq!(
        u16::from(fee_cfg.newer_transfer_fee.transfer_fee_basis_points),
        FEE_BPS
    );
    assert_eq!(u64::from(fee_cfg.newer_transfer_fee.maximum_fee), MAX_FEE);

    let pointer = state.get_extension::<MetadataPointer>().unwrap();
    assert_eq!(
        Option::<Pubkey>::from(pointer.metadata_address),
        Some(mint.pubkey())
    );

    let default_state = state.get_extension::<DefaultAccountState>().unwrap();
    assert_eq!(default_state.state, AccountState::Frozen as u8);

    let close_auth = state.get_extension::<MintCloseAuthority>().unwrap();
    assert_eq!(
        Option::<Pubkey>::from(close_auth.close_authority),
        Some(issuer.pubkey())
    );

    let anchor_state = AnchorStateWithExtensions::<AnchorMintState>::unpack(&acct.data).unwrap();
    let metadata = anchor_state
        .get_variable_len_extension::<TokenMetadata>()
        .unwrap();
    assert_eq!(metadata.name, "Remit USD");
    assert_eq!(metadata.symbol, "RUSD");
    assert_eq!(metadata.uri, "https://example.com/rusd.json");

    let close_ix = Instruction {
        program_id: ID,
        accounts: accounts::CloseRemittanceMint {
            mint: mint.pubkey(),
            destination: issuer.pubkey(),
            close_authority: issuer.pubkey(),
            token_program: TOKEN_2022_PROGRAM_ID,
        }
        .to_account_metas(None),
        data: instruction::CloseRemittanceMint {}.data(),
    };
    send(&mut svm, &issuer, &[close_ix], &[]);
    assert!(svm
        .get_account(&mint.pubkey())
        .map(|a| a.lamports == 0)
        .unwrap_or(true));
}

#[test]
fn accounts_start_frozen_and_kyc_thaw_is_per_account() {
    let (mut svm, issuer) = setup();
    let mint = create_v1_mint(&mut svm, &issuer, FEE_BPS, MAX_FEE);

    let relayer = Keypair::new();
    let alice = Keypair::new();
    let bob = Keypair::new();
    svm.airdrop(&relayer.pubkey(), 10_000_000_000).unwrap();

    let alice_ata = create_ata_by_relayer(&mut svm, &relayer, &alice.pubkey(), &mint.pubkey());

    let alice_acct = svm.get_account(&alice_ata).unwrap();
    let alice_state = StateWithExtensions::<TokenAccountState>::unpack(&alice_acct.data).unwrap();
    assert_eq!(alice_state.base.state, AccountState::Frozen);
    assert!(alice_state
        .get_extension_types()
        .unwrap()
        .contains(&ExtensionType::TransferFeeAmount));

    let mint_ix = mint_to(
        &TOKEN_2022_PROGRAM_ID,
        &mint.pubkey(),
        &alice_ata,
        &issuer.pubkey(),
        &[],
        1_000_000,
    )
    .unwrap();
    let logs = send_expect_err(&mut svm, &issuer, &[mint_ix.clone()], &[]);
    assert!(logs.contains("frozen") || logs.contains("Frozen"));

    thaw_account_kyc(&mut svm, &issuer, &mint.pubkey(), &alice_ata);

    let thawed_acct = svm.get_account(&alice_ata).unwrap();
    let thawed_state = StateWithExtensions::<TokenAccountState>::unpack(&thawed_acct.data).unwrap();
    assert_eq!(thawed_state.base.state, AccountState::Initialized);

    send(&mut svm, &issuer, &[mint_ix], &[]);

    let bob_ata = create_ata_by_relayer(&mut svm, &relayer, &bob.pubkey(), &mint.pubkey());
    let bob_acct = svm.get_account(&bob_ata).unwrap();
    let bob_state = StateWithExtensions::<TokenAccountState>::unpack(&bob_acct.data).unwrap();
    assert_eq!(bob_state.base.state, AccountState::Frozen);
}

#[test]
fn remittance_transfer_calculates_live_epoch_fee() {
    let (mut svm, issuer) = setup();
    let mint = create_v1_mint(&mut svm, &issuer, 100, MAX_FEE);

    let alice = Keypair::new();
    let bob = Keypair::new();
    svm.airdrop(&alice.pubkey(), 5_000_000_000).unwrap();

    let alice_ata = create_ata_by_relayer(&mut svm, &issuer, &alice.pubkey(), &mint.pubkey());
    let bob_ata = create_ata_by_relayer(&mut svm, &issuer, &bob.pubkey(), &mint.pubkey());
    thaw_account_kyc(&mut svm, &issuer, &mint.pubkey(), &alice_ata);
    thaw_account_kyc(&mut svm, &issuer, &mint.pubkey(), &bob_ata);

    send(
        &mut svm,
        &issuer,
        &[mint_to(
            &TOKEN_2022_PROGRAM_ID,
            &mint.pubkey(),
            &alice_ata,
            &issuer.pubkey(),
            &[],
            500_000,
        )
        .unwrap()],
        &[],
    );

    send(
        &mut svm,
        &issuer,
        &[set_transfer_fee(
            &TOKEN_2022_PROGRAM_ID,
            &mint.pubkey(),
            &issuer.pubkey(),
            &[],
            300,
            MAX_FEE,
        )
        .unwrap()],
        &[],
    );

    let transfer_ix = Instruction {
        program_id: ID,
        accounts: accounts::RemittanceTransfer {
            source: alice_ata,
            mint: mint.pubkey(),
            destination: bob_ata,
            authority: alice.pubkey(),
            token_program: TOKEN_2022_PROGRAM_ID,
        }
        .to_account_metas(None),
        data: instruction::RemittanceTransfer { amount: 100_000 }.data(),
    };
    send(&mut svm, &alice, &[transfer_ix.clone()], &[]);

    let bob_acct = svm.get_account(&bob_ata).unwrap();
    let bob_state = StateWithExtensions::<TokenAccountState>::unpack(&bob_acct.data).unwrap();
    let withheld_epoch_0: u64 = bob_state
        .get_extension::<TransferFeeAmount>()
        .unwrap()
        .withheld_amount
        .into();
    assert_eq!(bob_state.base.amount, 99_000);
    assert_eq!(withheld_epoch_0, 1_000);

    let mut clock: Clock = svm.get_sysvar();
    clock.epoch += 2;
    svm.set_sysvar(&clock);
    svm.expire_blockhash();

    send(&mut svm, &alice, &[transfer_ix], &[]);

    let bob_acct = svm.get_account(&bob_ata).unwrap();
    let bob_state = StateWithExtensions::<TokenAccountState>::unpack(&bob_acct.data).unwrap();
    let withheld_after_warp: u64 = bob_state
        .get_extension::<TransferFeeAmount>()
        .unwrap()
        .withheld_amount
        .into();
    assert_eq!(bob_state.base.amount, 99_000 + 97_000);
    assert_eq!(withheld_after_warp, 1_000 + 3_000);
}

#[test]
fn v2_mint_manual_approval_and_full_confidential_lifecycle() {
    let (mut svm, issuer) = setup();
    let regulator = Keypair::new();
    let relayer = Keypair::new();
    let alice_owner = Keypair::new();
    let bob_owner = Keypair::new();
    for kp in [&regulator, &relayer, &alice_owner, &bob_owner] {
        svm.airdrop(&kp.pubkey(), 20_000_000_000).unwrap();
    }

    let (mint, fee_elgamal) = create_v2_mint(&mut svm, &issuer, regulator.pubkey());

    let mint_acct = svm.get_account(&mint.pubkey()).unwrap();
    let mint_state = StateWithExtensions::<MintState>::unpack(&mint_acct.data).unwrap();
    let ct_mint = mint_state
        .get_extension::<ConfidentialTransferMint>()
        .unwrap();
    assert!(!bool::from(ct_mint.auto_approve_new_accounts));
    let perm = mint_state.get_extension::<PermanentDelegate>().unwrap();
    assert_eq!(
        Option::<Pubkey>::from(perm.delegate),
        Some(regulator.pubkey())
    );
    assert!(mint_state
        .get_extension::<ConfidentialTransferFeeConfig>()
        .is_ok());

    let alice_ata =
        create_ata_by_relayer(&mut svm, &relayer, &alice_owner.pubkey(), &mint.pubkey());
    let bob_ata = create_ata_by_relayer(&mut svm, &relayer, &bob_owner.pubkey(), &mint.pubkey());

    thaw_account_kyc(&mut svm, &issuer, &mint.pubkey(), &alice_ata);
    thaw_account_kyc(&mut svm, &issuer, &mint.pubkey(), &bob_ata);

    let (wrong_elgamal, wrong_aes) = derive_confidential_keys(&relayer, b"").unwrap();
    let wrong_proof = build_pubkey_validity_proof_data(&wrong_elgamal).unwrap();
    let bad_cfg_ixs = ct_ix::configure_account(
        &TOKEN_2022_PROGRAM_ID,
        &alice_ata,
        &mint.pubkey(),
        &wrong_aes.encrypt(0).into(),
        65_536,
        &relayer.pubkey(),
        &[],
        ProofLocation::InstructionOffset(NonZeroI8::new(1).unwrap(), &wrong_proof),
    )
    .unwrap();
    send_expect_err(&mut svm, &relayer, &bad_cfg_ixs, &[]);

    let alice = configure_owner_confidential(&mut svm, &alice_owner, &mint.pubkey(), alice_ata);
    let bob = configure_owner_confidential(&mut svm, &bob_owner, &mint.pubkey(), bob_ata);

    assert!(!bool::from(read_ct(&svm, &alice.ata).approved));
    assert!(!bool::from(read_ct(&svm, &bob.ata).approved));

    send(
        &mut svm,
        &issuer,
        &[mint_to(
            &TOKEN_2022_PROGRAM_ID,
            &mint.pubkey(),
            &alice.ata,
            &issuer.pubkey(),
            &[],
            100_000,
        )
        .unwrap()],
        &[],
    );

    let deposit_ix = Instruction {
        program_id: ID,
        accounts: accounts::DepositConfidential {
            token_account: alice.ata,
            mint: mint.pubkey(),
            authority: alice_owner.pubkey(),
            token_program: TOKEN_2022_PROGRAM_ID,
        }
        .to_account_metas(None),
        data: instruction::DepositConfidential {
            amount: 60_000,
            decimals: DECIMALS,
        }
        .data(),
    };
    send_expect_err(&mut svm, &alice_owner, &[deposit_ix.clone()], &[]);

    approve_confidential(&mut svm, &issuer, &mint.pubkey(), &alice.ata);
    approve_confidential(&mut svm, &issuer, &mint.pubkey(), &bob.ata);
    assert!(bool::from(read_ct(&svm, &alice.ata).approved));
    assert!(bool::from(read_ct(&svm, &bob.ata).approved));

    send(&mut svm, &alice_owner, &[deposit_ix], &[]);
    assert_eq!(
        decrypt_pending(&read_ct(&svm, &alice.ata), &alice.elgamal),
        60_000
    );

    apply_pending(&mut svm, &alice, &alice_owner);
    assert_eq!(
        decrypt_available(&read_ct(&svm, &alice.ata), &alice.elgamal),
        60_000
    );

    let transfer_amount = 20_000u64;
    let alice_ct = read_ct(&svm, &alice.ata);
    let alice_avail_cipher: ElGamalCiphertext = alice_ct.available_balance.try_into().unwrap();
    let alice_decryptable: AeCiphertext =
        alice_ct.decryptable_available_balance.try_into().unwrap();
    let bob_pubkey: ElGamalPubkey = read_ct(&svm, &bob.ata).elgamal_pubkey.try_into().unwrap();

    let proofs = transfer_with_fee_split_proof_data(
        &alice_avail_cipher,
        &alice_decryptable,
        transfer_amount,
        &alice.elgamal,
        &alice.aes,
        &bob_pubkey,
        None,
        fee_elgamal.pubkey(),
        FEE_BPS,
        MAX_FEE,
    )
    .unwrap();

    let eq_ctx = stage_proof(
        &mut svm,
        &alice_owner,
        ProofInstruction::VerifyCiphertextCommitmentEquality,
        &proofs.equality_proof_data,
    );
    let val_ctx = stage_proof(
        &mut svm,
        &alice_owner,
        ProofInstruction::VerifyBatchedGroupedCiphertext3HandlesValidity,
        &proofs
            .transfer_amount_ciphertext_validity_proof_data_with_ciphertext
            .proof_data,
    );
    let pct_ctx = stage_proof(
        &mut svm,
        &alice_owner,
        ProofInstruction::VerifyPercentageWithCap,
        &proofs.percentage_with_cap_proof_data,
    );
    let fee_val_ctx = stage_proof(
        &mut svm,
        &alice_owner,
        ProofInstruction::VerifyBatchedGroupedCiphertext2HandlesValidity,
        &proofs.fee_ciphertext_validity_proof_data,
    );
    let range_ctx = stage_proof(
        &mut svm,
        &alice_owner,
        ProofInstruction::VerifyBatchedRangeProofU256,
        &proofs.range_proof_data,
    );

    let new_alice_decryptable = alice.aes.encrypt(60_000 - transfer_amount);
    let ct_transfer_ixs = ct_ix::transfer_with_fee(
        &TOKEN_2022_PROGRAM_ID,
        &alice.ata,
        &mint.pubkey(),
        &bob.ata,
        &new_alice_decryptable.into(),
        &proofs
            .transfer_amount_ciphertext_validity_proof_data_with_ciphertext
            .ciphertext_lo,
        &proofs
            .transfer_amount_ciphertext_validity_proof_data_with_ciphertext
            .ciphertext_hi,
        &alice_owner.pubkey(),
        &[],
        ProofLocation::ContextStateAccount(&eq_ctx),
        ProofLocation::ContextStateAccount(&val_ctx),
        ProofLocation::ContextStateAccount(&pct_ctx),
        ProofLocation::ContextStateAccount(&fee_val_ctx),
        ProofLocation::ContextStateAccount(&range_ctx),
    )
    .unwrap();
    send(&mut svm, &alice_owner, &ct_transfer_ixs, &[]);
    close_contexts(
        &mut svm,
        &alice_owner,
        &[eq_ctx, val_ctx, pct_ctx, fee_val_ctx, range_ctx],
    );

    let expected_fee = transfer_amount * u64::from(FEE_BPS) / 10_000;
    let net_received = transfer_amount - expected_fee;
    assert_eq!(
        decrypt_pending(&read_ct(&svm, &bob.ata), &bob.elgamal),
        net_received
    );
    assert_eq!(decrypt_available(&read_ct(&svm, &bob.ata), &bob.elgamal), 0);

    let bob_acct = svm.get_account(&bob.ata).unwrap();
    let bob_state = StateWithExtensions::<TokenAccountState>::unpack(&bob_acct.data).unwrap();
    let withheld_cipher: ElGamalCiphertext = bob_state
        .get_extension::<ConfidentialTransferFeeAmount>()
        .unwrap()
        .withheld_amount
        .try_into()
        .unwrap();
    assert_eq!(
        fee_elgamal.secret().decrypt_u32(&withheld_cipher).unwrap(),
        expected_fee
    );

    apply_pending(&mut svm, &bob, &bob_owner);
    assert_eq!(
        decrypt_available(&read_ct(&svm, &bob.ata), &bob.elgamal),
        net_received
    );

    let withdraw_amount = 10_000u64;
    let bob_ct = read_ct(&svm, &bob.ata);
    let bob_avail_cipher: ElGamalCiphertext = bob_ct.available_balance.try_into().unwrap();
    let wproofs = withdraw_proof_data(
        &bob_avail_cipher,
        net_received,
        withdraw_amount,
        &bob.elgamal,
    )
    .unwrap();

    let weq_ctx = stage_proof(
        &mut svm,
        &bob_owner,
        ProofInstruction::VerifyCiphertextCommitmentEquality,
        &wproofs.equality_proof_data,
    );
    let wrange_ctx = stage_proof(
        &mut svm,
        &bob_owner,
        ProofInstruction::VerifyBatchedRangeProofU64,
        &wproofs.range_proof_data,
    );

    let new_bob_decryptable = bob.aes.encrypt(net_received - withdraw_amount);
    let withdraw_ixs = ct_ix::withdraw(
        &TOKEN_2022_PROGRAM_ID,
        &bob.ata,
        &mint.pubkey(),
        withdraw_amount,
        DECIMALS,
        &new_bob_decryptable.into(),
        &bob_owner.pubkey(),
        &[],
        ProofLocation::ContextStateAccount(&weq_ctx),
        ProofLocation::ContextStateAccount(&wrange_ctx),
    )
    .unwrap();
    send(&mut svm, &bob_owner, &withdraw_ixs, &[]);
    close_contexts(&mut svm, &bob_owner, &[weq_ctx, wrange_ctx]);

    let bob_acct = svm.get_account(&bob.ata).unwrap();
    let bob_state = StateWithExtensions::<TokenAccountState>::unpack(&bob_acct.data).unwrap();
    assert_eq!(bob_state.base.amount, withdraw_amount);
    assert_eq!(
        decrypt_available(&read_ct(&svm, &bob.ata), &bob.elgamal),
        net_received - withdraw_amount
    );
}

#[test]
fn permanent_delegate_seizes_public_funds_but_cannot_seize_confidential_funds() {
    let (mut svm, issuer) = setup();
    let regulator = Keypair::new();
    let holder_owner = Keypair::new();
    for kp in [&regulator, &holder_owner] {
        svm.airdrop(&kp.pubkey(), 20_000_000_000).unwrap();
    }

    let (mint, _) = create_v2_mint(&mut svm, &issuer, regulator.pubkey());

    let holder_ata =
        create_ata_by_relayer(&mut svm, &issuer, &holder_owner.pubkey(), &mint.pubkey());
    let treasury_ata =
        create_ata_by_relayer(&mut svm, &issuer, &regulator.pubkey(), &mint.pubkey());
    thaw_account_kyc(&mut svm, &issuer, &mint.pubkey(), &holder_ata);
    thaw_account_kyc(&mut svm, &issuer, &mint.pubkey(), &treasury_ata);

    let holder = configure_owner_confidential(&mut svm, &holder_owner, &mint.pubkey(), holder_ata);
    approve_confidential(&mut svm, &issuer, &mint.pubkey(), &holder.ata);

    send(
        &mut svm,
        &issuer,
        &[mint_to(
            &TOKEN_2022_PROGRAM_ID,
            &mint.pubkey(),
            &holder.ata,
            &issuer.pubkey(),
            &[],
            100_000,
        )
        .unwrap()],
        &[],
    );

    let deposit_ix = Instruction {
        program_id: ID,
        accounts: accounts::DepositConfidential {
            token_account: holder.ata,
            mint: mint.pubkey(),
            authority: holder_owner.pubkey(),
            token_program: TOKEN_2022_PROGRAM_ID,
        }
        .to_account_metas(None),
        data: instruction::DepositConfidential {
            amount: 60_000,
            decimals: DECIMALS,
        }
        .data(),
    };
    send(&mut svm, &holder_owner, &[deposit_ix], &[]);
    apply_pending(&mut svm, &holder, &holder_owner);

    let seize_public_ix = Instruction {
        program_id: ID,
        accounts: accounts::PermanentDelegateSeize {
            source: holder.ata,
            mint: mint.pubkey(),
            destination: treasury_ata,
            permanent_delegate: regulator.pubkey(),
            token_program: TOKEN_2022_PROGRAM_ID,
        }
        .to_account_metas(None),
        data: instruction::PermanentDelegateSeize {
            amount: 40_000,
            decimals: DECIMALS,
        }
        .data(),
    };
    send(&mut svm, &regulator, &[seize_public_ix], &[]);

    let holder_acct = svm.get_account(&holder.ata).unwrap();
    let holder_state = StateWithExtensions::<TokenAccountState>::unpack(&holder_acct.data).unwrap();
    assert_eq!(holder_state.base.amount, 0);
    assert_eq!(
        decrypt_available(&read_ct(&svm, &holder.ata), &holder.elgamal),
        60_000
    );

    let seize_confidential_attempt = Instruction {
        program_id: ID,
        accounts: accounts::PermanentDelegateSeize {
            source: holder.ata,
            mint: mint.pubkey(),
            destination: treasury_ata,
            permanent_delegate: regulator.pubkey(),
            token_program: TOKEN_2022_PROGRAM_ID,
        }
        .to_account_metas(None),
        data: instruction::PermanentDelegateSeize {
            amount: 1,
            decimals: DECIMALS,
        }
        .data(),
    };
    send_expect_err(&mut svm, &regulator, &[seize_confidential_attempt], &[]);
}
