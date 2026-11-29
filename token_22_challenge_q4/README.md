# Token-2022 Remittance Stablecoin

My Q4 Token-2022 assignment extending the class `t22` reference repo into a remittance stablecoin (`RUSD`).

The first mint (`v1`) stacks `TransferFeeConfig`, `MetadataPointer` (pointed at the mint itself with on-chain `TokenMetadata`), `DefaultAccountState` (`Frozen`), and `MintCloseAuthority`, all sized with `ExtensionType::try_calculate_account_len` and initialized before `InitializeMint2`. Every new holder account starts frozen until `thaw_kyc_account` clears that individual account, and transfers calculate the live fee for the current epoch via `calculate_epoch_fee` before calling `transfer_checked_with_fee`.

The re-issued mint (`v2`) carries those extensions forward and adds `PermanentDelegate`, `ConfidentialTransferMint` (`auto_approve_new_accounts = false`), and `ConfidentialTransferFeeConfig`.

## Instructions (`src/remittance.rs`)

| Instruction | What it does |
| --- | --- |
| `create_remittance_mint` | Allocates and initializes the `v1` mint with transfer fees, self-pointing metadata, frozen default account state, and mint close authority, then writes on-chain metadata. |
| `remittance_transfer` | Unpacks the mint with `StateWithExtensions`, calculates the fee for `Clock::get()?.epoch`, and invokes `transfer_checked_with_fee`. |
| `thaw_kyc_account` | Thaws a single holder account using the freeze authority without changing the mint's default frozen state. |
| `close_remittance_mint` | Closes a zero-supply mint using the mint close authority. |
| `create_compliant_confidential_mint` | Re-issues the mint (`v2`) adding `PermanentDelegate`, manual-approval `ConfidentialTransferMint`, and `ConfidentialTransferFeeConfig`. |
| `approve_confidential_account` | Approves an owner-configured confidential token account on a manual-approval mint. |

## Written Finding: Sanctioned User Enters Confidential Balance Before Seizure

If a sanctioned user deposits their tokens into the confidential system (`Deposit` into `pending`, or `ApplyPendingBalance` into `available`) before the permanent delegate acts, **the permanent delegate can no longer seize or burn those funds**:

1. **Public balance drops to zero:** `Deposit` debits `token_account.base.amount` and moves the value into encrypted extension state (`ConfidentialTransferAccount`). Any `TransferChecked` or `Burn` signed by the `PermanentDelegate` only reads `base.amount` and fails with `InsufficientFunds`.
2. **Confidential instructions reject the permanent delegate:** Token-2022 only checks `PermanentDelegate` on public transfers and burns. Confidential `Withdraw`, `Transfer`, and `ApplyPendingBalance` call `Processor::validate_owner` strictly against `token_account.base.owner`.
3. **Cryptographic key requirement:** Moving funds out of `available_balance` requires zero-knowledge equality and range proofs built with the holder's ElGamal secret key, plus a new balance encrypted under the holder's AES key. The issuer holds neither key (an auditor ElGamal key on the mint only decrypts transfer amounts in flight, not account balances or spend proofs).

**What the issuer can still do:** Calling `FreezeAccount` via the mint's `freeze_authority` still locks the account, because confidential `Transfer` and `Withdraw` both check `token_account.base.is_frozen()` and revert with `AccountFrozen`. The sanctioned funds are immobilized on-chain, even though the issuer cannot claw them back into treasury or burn them from supply.

## Run the tests

Run these commands from this directory:

```sh
cargo build-sbf
cargo test --test remittance
```

To run the full workspace test suite (including the baseline `test_initialize`, `authority`, and `confidential` tests):

```sh
cargo test
```
