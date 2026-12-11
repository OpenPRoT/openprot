// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Renders a VeeR pw_kernel system config template with the values of one
//! product.
//!
//! The values file is the output of `system_config_values`: each line is a
//! placeholder, a space and its value. A placeholder that the file does not
//! define stays in the output.
//!
//! Usage: render_system_config <values> <template> <output>

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, values, template, output] = args.as_slice() else {
        panic!("usage: render_system_config <values> <template> <output>");
    };

    let values =
        std::fs::read_to_string(values).unwrap_or_else(|e| panic!("reading {values}: {e}"));
    let mut rendered =
        std::fs::read_to_string(template).unwrap_or_else(|e| panic!("reading {template}: {e}"));
    for line in values.lines() {
        let (placeholder, value) = line
            .split_once(' ')
            .unwrap_or_else(|| panic!("malformed line in the values file: {line:?}"));
        rendered = rendered.replace(placeholder, value);
    }

    std::fs::write(output, rendered).unwrap_or_else(|e| panic!("writing {output}: {e}"));
}
