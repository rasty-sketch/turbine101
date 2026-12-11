# NFT Staking Core

This Anchor program implements Task 1 of the [Core Plugins challenge](challenge.md). It builds on [Andreia Canadas's NFT Staking Core starter](https://github.com/AndreiaCanadas/nft-staking-core).

---

## How it works

Users keep their Core NFTs in their wallets while staked. They can claim rewards during the stake, unstake after the minimum period, or burn the NFT for a one-time bonus. Rewards accrue in full days and are minted to the user's associated token account (ATA).

The staking state is stored directly on the NFT using the **Attribute Plugin**, and the NFT is locked using the **FreezeDelegate Plugin**.

---

## Plugins

### FreezeDelegate Plugin

The **FreezeDelegate Plugin** is an **owner-managed plugin** that allows a delegate to freeze and thaw an asset. While frozen, the asset cannot be transferred. Freezing is as simple as toggling a boolean in the plugin data.

When staking, the plugin is added (or updated if it already exists from a previous stake cycle) and the asset is frozen. On unstake, the asset is unfreezed.

### Attribute Plugin

The **Attribute Plugin** is an **authority-managed plugin** that stores key-value pairs directly on the asset, on-chain. This allows programs to read and write traits without touching off-chain metadata.

The NFT holds the staking and reward attributes:
- `staked` — `"true"` when the NFT is currently staked, `"false"` otherwise
- `staked_at` — the Unix timestamp when the NFT was staked (reset to `"0"` on unstake)
- `last_claimed_at` — the end of the last paid reward day
- `stake_counted` — whether the current stake is included in the collection count

The Collection's Attributes plugin stores `total_staked`. The program increments it on stake and decrements it on unstake or burn. Stakes created before the counter was introduced enter the count when restaked.

---

## Program State

The `Config` account is a PDA scoped to each collection and holds the staking configuration:

```rust
#[account]
pub struct Config {
    pub points_per_stake: u32,  // reward tokens earned per day
    pub freeze_period: u8,      // minimum days before unstaking is allowed
    pub rewards_bump: u8,
    pub config_bump: u8,
}
```

The `Config` account also acts as the mint authority for the rewards token, which is a separate SPL token mint derived as a PDA from the config.

---

## Instructions

### `create_collection`

Creates a new Metaplex Core collection. The update authority is a PDA derived from the collection key, so the program is the sole authority over NFTs in the collection.

### `mint_nft`

Mints a new Core NFT into the collection. The update authority is the collection, ensuring the program can manage plugins.

### `initialize_config`

Sets up the staking configuration for a collection. Initializes the `Config` account and the rewards token mint. Only needs to be called once per collection.

### `stake`

Stakes an NFT from the collection.

- Verifies the user is the owner of the NFT and that the NFT belongs to the collection
- Adds (or updates) the Attribute Plugin with `staked = true` and `staked_at = <current timestamp>`
- Adds the FreezeDelegate Plugin if this is the first time staking; otherwise updates the existing one

### `unstake`

Unstakes the NFT and mints rewards to the user.

- Validates the NFT is currently staked
- Checks that the minimum freeze period has elapsed
- Mints rewards for any full days that have yet to be paid
- Resets the staking attributes (`staked = false`, `staked_at = 0`)
- Thaws the asset (FreezeDelegate plugin stays on the asset with `false` state)

### `claim_rewards`

Pays rewards for full unpaid days and leaves the NFT frozen. The original stake timestamp still determines when unstaking is allowed.

### `burn_staked_nft`

Thaws and burns the NFT in one transaction using `BurnDelegate`. The owner receives any unpaid rewards plus a bonus equal to 100 days of rewards.

---

## Architecture walkthrough

### Account constraints

The `Stake` and `Unstake` contexts both verify:
- The NFT's `owner` matches the signer
- The NFT's `update_authority` is the collection
- The collection's `update_authority` is the program's PDA

### PDA structure

| Account | Seeds |
|---|---|
| Update Authority | `["update_authority", collection]` |
| Config | `["config", collection]` |
| Rewards Mint | `["rewards", config]` |

---

## Dependencies

```toml
anchor-lang = "0.32.1"
anchor-spl = "0.32.1"
mpl-core = { version = "0.11.1", features = ["anchor"] }
```

## Run locally

Use Anchor CLI 0.32.1, the Solana CLI, Yarn, and Surfpool. Generate a local Solana wallet with `solana-keygen new` if you don't already have one.

```sh
yarn install --frozen-lockfile
anchor build
anchor keys sync
```

Start Surfpool with `surfpool start` in a separate terminal. The integration tests use its time-travel RPC to exercise the staking period.

```sh
anchor test --skip-local-validator
```
