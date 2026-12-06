# WP1 live delta observed during WP2

WP2 did not edit, copy into, or chase the live WP1 workspace. The initial 33-file manifest was treated as the task-start baseline. The live workspace then changed while WP2 was reading contracts.

## Frozen WP2 input

`wp1-used-contract-snapshot.sha256` records the exact bytes used by WP2:

- All files use the task-start 33-file manifest hashes, except the two files re-read after drift and explicitly frozen at their then-current hashes:
  - `crates/mgo-core/src/phase1/human.rs`: `2cc988fe70edcea0446e52461baba51fd1de17fc231784c57d7decc4094c60a0`
  - `crates/mgo-core/src/phase1/session.rs`: `13a590481e0b4ce5023fd421b35587966c7626bb082e64f3690bba262143679b`
- The test files were not semantically imported. Their task-start manifest hashes remain the recorded input hashes.

## Observed drift

| WP1 file | Task-start hash | Last observed live hash | WP2 handling |
|---|---|---|---|
| `crates/mgo-core/src/phase1/human.rs` | `3703e3fb9988ec448d7e4d3d47b7a427fe0c478038d55f20c897a375ad392992` | `2cc988fe70edcea0446e52461baba51fd1de17fc231784c57d7decc4094c60a0` | Re-read once, froze the observed bytes, recorded the delta. |
| `crates/mgo-core/src/phase1/session.rs` | `539df52e1c70fe671cafc33a512224bf1842c52f86bea39ba94b9d1ffb257efe` | `13a590481e0b4ce5023fd421b35587966c7626bb082e64f3690bba262143679b` | Re-read once, froze the observed bytes, recorded the delta. |
| `crates/mgo-core/tests/phase1_contract.rs` | `5159f60c77c8eeb626b79cf1a4a24276257fab260c99bc488c4e8285423c90bc` | `fcc2c5db7ec67f3bcd467a3305e84961106e6554e2967c07e9e97f5e6458220f` | Not used semantically; integration must refresh its own test snapshot. |
| `crates/mgo-protocol/tests/phase1_wire.rs` | `7ebe8dc1423728a803ae1bc11f3750be7f9426f27548b97dc7abad3ef1e2dad4` | `4da98c88d6112f2413c04d7e9f2727429555ae216243fb0acfe3475702f7da5c` | Not used semantically; integration must refresh its own test snapshot. |

The last observation is not a claim that the live workspace stopped changing. WP2 stopped polling after recording the drift.

## Architecture version delta

- ADR 0002 used by WP2: `3a18caa2ff2f6538aebd80fe4d5d2a3305d44336adbf9b2c9138eb359e144e9c`.
- Revised architecture used as the provisional two-mode/four-direction source: `c3737d259976c0c79e1aff7fd144d1b1ae00c0e92ae6b4403473344e6fccc2cf`.
- ADR 0002 references historical architecture hash `57de65cbfd8f09b05b31116b9f74664c03f2c7ed7cf1d25aef42043c2ab7e0c0`, not the revised hash above.

## Integration requirement

WP1 integration must choose and record one final WP1 contract snapshot, then rerun the WP2 checker against the corresponding vectors. WP2 vectors intentionally preserve the older historical result taxonomy while adding the revised effect-confirmation and delivery-disposition dimensions; they do not mutate WP1 semantics.
