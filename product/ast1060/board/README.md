# ast1060_board

Hardware initialization for AST1060 products.

`Ast10x0Board` takes a descriptor that lists the pin control groups to apply
and the I2C controllers to bring up. Its `init` method applies the descriptor
once at boot.

## Responsibilities

- Apply the pin control groups through the SCU
- Enable the clock of the I2C block, reset it, and bring up each I2C controller
  in the descriptor
- Create the `HaceDevice`
- Set the pin control, external mux and policy of the SPI monitors
  (`spim_wiring`), and implement `SpiMonitorControl` (`spi_monitor`)

## Build

```bash
bazelisk build --config=ast1060_qemu //product/ast1060/board:ast1060_board
```
