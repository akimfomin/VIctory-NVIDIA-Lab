# TuxBox meshlet and position decoding

Adapted from the TuxBox contributors' Apache-2.0 implementation at
a359de66fb72eb7d02d3fceb82b6d9fb1aa9644f.

- Original code: https://github.com/brcly/TuxBox/tree/a359de66fb72eb7d02d3fceb82b6d9fb1aa9644f/runtime/d3d12/src/commands/build_raytracing
- Original files: meshlet_indices.rs and packed_positions.rs
- Adaptation: common bounded input reader, checked allocation and offsets,
  output limited to the vertices addressed by the decoded index list.
- The original license is included in this directory.
