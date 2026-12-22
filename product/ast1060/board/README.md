# ast1060_board

Board-level integration crate for AST10x0 platforms.

This crate owns board-level hardware initialization and board-selected SGPIOM
configuration for AST10x0 targets.

## Responsibilities

- Apply board pinctrl groups via SCU
- Gate/reset board-level peripherals needed at boot (currently I2C flow)
- Export board descriptor metadata used by runtime init
- Consume generated SGPIOM configuration selected at board build time

SGPIOM policy is board-owned here, while SGPIOM execution remains in
`//product/ast1060/chip/peripherals`.

## SGPIOM JSON Pipeline (Bazel)

The board package wires SGPIOM JSON tooling into Bazel with these targets:

- `//product/ast1060/board:sgpiom_validate`
- `//product/ast1060/board:sgpiom_merged`
- `//product/ast1060/board:sgpiom_generate`
- `//product/ast1060/board:sgpiom_check`
- `//product/ast1060/board:sgpiom_report`

Generated artifact compiled into this crate:

- `sgpiom_config_generated.rs`

See `//product/ast1060/tools/sgpiom/README.md` for CLI details and manifest format.

## Build

```
bazelisk build --config=ast1060_qemu //product/ast1060/board:ast1060_board
```

For AST1060 hardware config and SGPIOM pipeline artifacts:

```bash
bazelisk build --config=ast1060_test_harness \
	//product/ast1060/board:ast1060_board \
	//product/ast1060/board:sgpiom_validate \
	//product/ast1060/board:sgpiom_merged \
	//product/ast1060/board:sgpiom_generate \
	//product/ast1060/board:sgpiom_check \
	//product/ast1060/board:sgpiom_report
```
