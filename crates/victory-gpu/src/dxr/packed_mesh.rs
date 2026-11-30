// SPDX-License-Identifier: Apache-2.0
//! Console meshlet index and vertex decoding, adapted from TuxBox.
//! See third_party/tuxbox-bvh for provenance and the license.

pub(super) const MESHLET_INDEX_FORMAT: u32 = 53;
pub(super) const PACKED_POSITION_FORMAT: u32 = 16;
const FLOAT3: u32 = 6;
const INDEX_HEADER: usize = 12;
const MESHLET_RECORD: usize = 16;
const POSITION_HEADER: usize = 32;
const MAX_STREAM_BYTES: usize = 64 << 20;

#[derive(Clone, Copy)]
pub(super) struct PackedInput {
    pub(super) vertex_format: u32,
    pub(super) index_count: u32,
    pub(super) index_buffer: u64,
    pub(super) vertex_buffer: u64,
    pub(super) vertex_stride: u64,
}

pub(super) struct Mesh {
    pub(super) vertices: Vec<[f32; 3]>,
    pub(super) indices: Vec<u32>,
}

fn read_exact(
    read: &mut impl FnMut(u64, usize) -> Option<Vec<u8>>,
    address: u64,
    count: usize,
) -> Option<Vec<u8>> {
    if address == 0 || count == 0 || count > MAX_STREAM_BYTES {
        return None;
    }
    address.checked_add(count as u64)?;
    let bytes = read(address, count)?;
    (bytes.len() == count).then_some(bytes)
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn meshlet_base(tables: &[u8], meshlets: usize, code: u32) -> Option<usize> {
    let meshlet = (code >> 21) as usize;
    if meshlet >= meshlets {
        return None;
    }
    let start = meshlet * MESHLET_RECORD;
    let low = word(tables, start);
    let high = word(tables, start + 4);
    Some(2 * (((low << 2) & 0x1_0000) | (high & 0xffff)) as usize)
}

fn indices(
    address: u64,
    count: u32,
    read: &mut impl FnMut(u64, usize) -> Option<Vec<u8>>,
) -> Option<Vec<u32>> {
    if count == 0 || !count.is_multiple_of(3) || count as usize > MAX_STREAM_BYTES / 4 {
        return None;
    }
    let triangles = (count / 3) as usize;
    let header = read_exact(read, address, INDEX_HEADER)?;
    let first = word(&header, 0);
    if first & 0x8000_0000 == 0 || word(&header, 4) as usize != triangles {
        return None;
    }
    let meshlets = (first & 0x1ffff) as usize;
    let records = meshlets * MESHLET_RECORD;
    let table_bytes = records + triangles * 4;
    let table_address = address.checked_add(INDEX_HEADER as u64)?;
    let tables = read_exact(read, table_address, table_bytes)?;
    let mut extent = 0;
    for k in 0..triangles {
        let code = word(&tables, records + 4 * k);
        let base = meshlet_base(&tables, meshlets, code)?;
        let last = (code & 0x7f).max((code >> 7) & 0x7f).max((code >> 14) & 0x7f) as usize;
        extent = extent.max(base + 2 * (last + 1));
    }
    let lists_address = table_address.checked_add(table_bytes as u64)?;
    let lists = read_exact(read, lists_address, extent)?;
    let mut output = Vec::with_capacity(count as usize);
    for k in 0..triangles {
        let code = word(&tables, records + 4 * k);
        let base = meshlet_base(&tables, meshlets, code)?;
        for shift in [0, 7, 14] {
            let at = base + 2 * ((code >> shift) & 0x7f) as usize;
            output.push(u32::from(u16::from_le_bytes(lists[at..at + 2].try_into().ok()?)));
        }
    }
    Some(output)
}

fn float(bytes: &[u8], offset: usize) -> f32 {
    f32::from_bits(word(bytes, offset))
}

fn positions(
    input: PackedInput,
    vertices: usize,
    read: &mut impl FnMut(u64, usize) -> Option<Vec<u8>>,
) -> Option<Vec<[f32; 3]>> {
    let (stride, width) = match input.vertex_format {
        FLOAT3 => (usize::try_from(input.vertex_stride).ok()?, 12),
        PACKED_POSITION_FORMAT => ((input.vertex_stride & 0x3fff) as usize, 8),
        _ => return None,
    };
    if stride < width {
        return None;
    }
    let size = vertices.checked_sub(1)?.checked_mul(stride)?.checked_add(width)?;
    let bytes = read_exact(read, input.vertex_buffer, size)?;
    if input.vertex_format == FLOAT3 {
        return (0..vertices)
            .map(|k| {
                let base = k * stride;
                let xyz = [float(&bytes, base), float(&bytes, base + 4), float(&bytes, base + 8)];
                xyz.into_iter().all(f32::is_finite).then_some(xyz)
            })
            .collect();
    }
    let start = input.vertex_buffer.checked_sub(POSITION_HEADER as u64)?;
    let header = read_exact(read, start, POSITION_HEADER)?;
    let origin = [float(&header, 0), float(&header, 4), float(&header, 8)];
    let scale = [float(&header, 16), float(&header, 20), float(&header, 24)];
    if !origin.iter().chain(&scale).all(|x| x.is_finite()) {
        return None;
    }
    let order = word(&header, 12);
    (0..vertices)
        .map(|k| {
            let at = k * stride;
            let (low, high) = (word(&bytes, at), word(&bytes, at + 4));
            let q = [low >> 8, (high & 0xffff) << 8 | (low & 0xff), high >> 16];
            let [a, b, c] = std::array::from_fn(|i| q[i] as f32 * scale[i] + origin[i]);
            let xyz = match order {
                0 => [c, b, a],
                1 => [b, c, a],
                _ => [a, b, c],
            };
            xyz.into_iter().all(f32::is_finite).then_some(xyz)
        })
        .collect()
}

/// Decode a complete meshlet-indexed triangle input from a caller's
/// consistent memory snapshot. The index list determines the vertex extent.
pub(super) fn decode(
    input: PackedInput,
    mut read: impl FnMut(u64, usize) -> Option<Vec<u8>>,
) -> Option<Mesh> {
    let indices = indices(input.index_buffer, input.index_count, &mut read)?;
    let vertex_count = *indices.iter().max()? as usize + 1;
    let vertices = positions(input, vertex_count, &mut read)?;
    Some(Mesh { vertices, indices })
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn index_bytes() -> Vec<u8> {
        let words = [0x8000_0002u32, 2, 0, 0, 0, 0, 0, 0, 3, 0, 0, (2 << 14) | (1 << 7),
            (1 << 21) | (1 << 14) | (2 << 7)];
        let mut result: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        result.extend([1u16, 2, 3, 3, 0, 1].into_iter().flat_map(u16::to_le_bytes));
        result
    }

    fn reader(bytes: &[u8]) -> impl FnMut(u64, usize) -> Option<Vec<u8>> + '_ {
        |address, count| {
            let offset = usize::try_from(address.checked_sub(4096)?).ok()?;
            bytes.get(offset..offset.checked_add(count)?).map(<[u8]>::to_vec)
        }
    }

    #[test]
    fn packed_mesh_indices_keep_triangle_order_across_two_meshlets() {
        assert_eq!(indices(4096, 6, &mut reader(&index_bytes())), Some(vec![1, 2, 3, 3, 1, 0]));
    }

    #[test]
    fn packed_mesh_rejects_short_lists_and_wrong_counts() {
        let bytes = index_bytes();
        assert!(indices(4096, 6, &mut reader(&bytes[..bytes.len() - 1])).is_none());
        assert!(indices(4096, 3, &mut reader(&bytes)).is_none());
        assert!(indices(4096, 0, &mut reader(&bytes)).is_none());
        assert!(indices(4096, 6, &mut |_, count| Some(vec![0; count - 1])).is_none());
    }

    #[test]
    fn packed_mesh_rejects_nonfinite_positions() {
        let data = [f32::INFINITY.to_bits(), 0, 0]
            .into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        let input = PackedInput {
            vertex_format: FLOAT3, vertex_stride: 12, index_buffer: 0,
            index_count: 0, vertex_buffer: 4096,
        };
        assert!(positions(input, 1, &mut reader(&data)).is_none());
    }
}
