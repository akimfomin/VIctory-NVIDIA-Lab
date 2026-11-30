use super::{BuildDesc, Geometry, geometries, packed_mesh, title_bytes};

use std::sync::atomic::{AtomicU32, Ordering};

use std::sync::{LazyLock, Mutex, OnceLock};

use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN,
};

use super::packed_mesh::MESHLET_INDEX_FORMAT;
const TRIANGLES: usize = 0;
const TOP: usize = 1;
const MESHLET: usize = 2;
const OTHER_VERTEX_FORMAT: usize = 3;
const PROCEDURAL: usize = 4;
const UNREADABLE: usize = 5;
const INVALID: usize = 6;
const KINDS: usize = 7;

#[derive(Clone, Copy, Default)]
struct Counts {
    kinds: [u64; KINDS],
    descriptions: u64,
    updates: u64,
    vertex_bytes: u64,
    index_bytes: u64,
    transforms: u64,
    sampled_meshlets: u64,
    decoded_meshlets: u64,
    decoded_triangles: u64,
    decoded_vertices: u64,
    packed_vertices: u64,
}

impl Counts {
    fn add(&mut self, other: Self) {
        for (total, count) in self.kinds.iter_mut().zip(other.kinds) {
            *total += count;
        }
        self.descriptions += other.descriptions;
        self.updates += other.updates;
        self.vertex_bytes = self.vertex_bytes.saturating_add(other.vertex_bytes);
        self.index_bytes = self.index_bytes.saturating_add(other.index_bytes);
        self.transforms += other.transforms;
        self.sampled_meshlets += other.sampled_meshlets;
        self.decoded_meshlets += other.decoded_meshlets;
        self.decoded_triangles += other.decoded_triangles;
        self.decoded_vertices += other.decoded_vertices;
        self.packed_vertices += other.packed_vertices;
    }

}

#[derive(Default)]
struct Census {
    dynamic: Counts,
    rehydrated: Counts,
}

static CENSUS: LazyLock<Mutex<Census>> = LazyLock::new(|| Mutex::new(Census::default()));

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        crate::pipeline::builder_allowed()
            && std::env::var_os("VICTORY_BVH_NATIVE_CENSUS").is_some_and(|v| v == "1")
    })
}

/// Validate the byte extent before a caller attempts to resolve a guest
/// address to a host GPU buffer. The last vertex only needs its XYZ.
fn span(address: u64, count: u32, stride: u64, width: u64, alignment: u64) -> Option<u64> {
    let len = u64::from(count.checked_sub(1)?).checked_mul(stride)?.checked_add(width)?;
    let end = address.checked_add(len)?;
    (address != 0 && address.is_multiple_of(alignment) && end <= 1 << 40).then_some(len)
}

/// The conservative first native input subset. Others still go through
/// the original builder. This checks the descriptor, not residency of
/// its vertex, index or matrix data in a host resource.
fn triangle_sizes(geometry: Geometry) -> Result<(u64, u64, bool), usize> {
    let Geometry::Triangles {
        flags, transform, index_format, vertex_format, indices, vertices,
        index_buffer, vertex_buffer, vertex_stride,
    } = geometry else {
        return Err(PROCEDURAL);
    };

    if index_format == MESHLET_INDEX_FORMAT {
        return Err(MESHLET);
    }
    if vertex_format != DXGI_FORMAT_R32G32B32_FLOAT.0 as u32 {
        return Err(OTHER_VERTEX_FORMAT);
    }
    if flags & !3 != 0 || vertex_stride < 12 || !vertex_stride.is_multiple_of(4) {
        return Err(INVALID);
    }
    if transform != 0 && span(transform, 1, 48, 48, 16).is_none() {
        return Err(INVALID);
    }
    let vertex_bytes = span(vertex_buffer, vertices, vertex_stride, 12, 4).ok_or(INVALID)?;
    let index_bytes = if indices == 0 {
        if index_buffer != 0 || index_format != DXGI_FORMAT_UNKNOWN.0 as u32 || !vertices.is_multiple_of(3) {
            return Err(INVALID);
        }
        0
    } else {
        if !indices.is_multiple_of(3) {
            return Err(INVALID);
        }
        let size = match index_format {
            value if value == DXGI_FORMAT_R16_UINT.0 as u32 => 2,
            value if value == DXGI_FORMAT_R32_UINT.0 as u32 => 4,
            _ => return Err(INVALID),
        };
        span(index_buffer, indices, size, size, size).ok_or(INVALID)?
    };
    Ok((vertex_bytes, index_bytes, transform != 0))
}

fn classify(desc: BuildDesc, geometry: Option<Vec<Geometry>>) -> Counts {
    let mut counts = Counts {
        descriptions: 1,
        updates: u64::from(desc.inputs.flags & super::PERFORM_UPDATE != 0),
        ..Counts::default()
    };
    if desc.inputs.top {
        counts.kinds[TOP] = 1;
        return counts;
    }
    let Some(geometry) = geometry else {
        counts.kinds[UNREADABLE] = 1;
        return counts;
    };
    // A native BLAS can replace the original only when all its geometry
    // entries are represented. Preserve every rejection reason in the log.
    for part in geometry {
        match triangle_sizes(part) {
            Ok((vertices, indices, transform)) => {
                counts.vertex_bytes += vertices;
                counts.index_bytes += indices;
                counts.transforms += u64::from(transform);
            }
            Err(kind) => counts.kinds[kind] = 1,
        }
    }
    if counts.kinds.iter().all(|&count| count == 0) {
        counts.kinds[TRIANGLES] = 1;
    } else {
        counts.vertex_bytes = 0;
        counts.index_bytes = 0;
        counts.transforms = 0;
    }
    counts
}

// A few CPU-readable samples show whether the descriptor and decoding
// agree. Their data is never used for rendering. A GPU producer still
// needs a synchronized snapshot before constructing a native scene.
fn sample_meshlet(geometry: &[Geometry], rehydrating: bool, counts: &mut Counts) {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    static SAMPLES: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    let slots = &SAMPLES[usize::from(rehydrating)];
    if slots.load(Ordering::Relaxed) >= 8 {
        return;
    }
    let Some(input) = geometry.iter().find_map(|g| {
        let Geometry::Triangles {
            index_format, vertex_format, indices, index_buffer, vertex_buffer, vertex_stride, ..
        } = *g else { return None };
        (index_format == MESHLET_INDEX_FORMAT).then_some(packed_mesh::PackedInput {
            vertex_format, index_count: indices, index_buffer, vertex_buffer, vertex_stride,
        })
    }) else { return };
    if slots.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < 8).then_some(n + 1)).is_err() {
        return;
    }
    counts.sampled_meshlets += 1;
    let mut remaining = 1usize << 20;
    let mesh = packed_mesh::decode(input, |address, len| {
        if address.checked_add(len as u64)? > 1 << 40 {
            return None;
        }
        remaining = remaining.checked_sub(len)?;
        let mut bytes = vec![0; len];
        let mut read = 0;
        // ReadProcessMemory checks that the entire requested range is
        // readable. It also fails cleanly if pages have been released.
        let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), address as *const _,
            bytes.as_mut_ptr().cast(), len, &mut read) != 0 };
        (ok && read == len).then_some(bytes)
    });
    if let Some(mesh) = mesh {
        counts.decoded_meshlets += 1;
        counts.decoded_triangles += (mesh.indices.len() / 3) as u64;
        counts.decoded_vertices += mesh.vertices.len() as u64;
        counts.packed_vertices += u64::from(input.vertex_format == packed_mesh::PACKED_POSITION_FORMAT);
    }
}

pub(super) fn observe(n: u32, start: u64, stride: u64, packed: bool) {
    let mut batch = Counts::default();
    for k in 0..u64::from(n.min(4096)) {
        let description = start.checked_add(k * stride)
            .and_then(|address| title_bytes(address, super::BUILD_DESC_BYTES))
            .as_deref().and_then(BuildDesc::parse);
        if let Some(desc) = description {
            let geometry = geometries(&desc.inputs);
            if let Some(geometry) = geometry.as_deref() {
                sample_meshlet(geometry, packed, &mut batch);
            }
            batch.add(classify(desc, geometry));
        } else {
            batch.descriptions += 1;
            batch.kinds[UNREADABLE] += 1;
        }
    }
    if batch.descriptions == 0 {
        return;
    }
    let mut state = CENSUS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let counts = if packed { &mut state.rehydrated } else { &mut state.dynamic };
    let before = counts.descriptions;
    counts.add(batch);
    let counts = *counts;
    drop(state);
    let count = counts.descriptions;
    if before == 0 || before / 128 != count / 128 {
        // One BLAS with two incompatible layouts contributes to both
        // rejection categories. No title addresses or asset bytes are logged.
        tracing::info!(
            source = if packed { "rehydrate" } else { "build" },
            descriptions = count,
            updates = counts.updates,
            direct_triangle_shapes = counts.kinds[TRIANGLES],
            top_level = counts.kinds[TOP],
            meshlet_index = counts.kinds[MESHLET],
            other_vertex_format = counts.kinds[OTHER_VERTEX_FORMAT],
            procedural = counts.kinds[PROCEDURAL],
            unreadable = counts.kinds[UNREADABLE],
            invalid = counts.kinds[INVALID],
            vertex_bytes = counts.vertex_bytes,
            index_bytes = counts.index_bytes,
            transforms = counts.transforms,
            sampled_meshlets = counts.sampled_meshlets,
            decoded_meshlets = counts.decoded_meshlets,
            decoded_triangles = counts.decoded_triangles,
            decoded_vertices = counts.decoded_vertices,
            packed_vertices = counts.packed_vertices,
            "native BVH input coverage"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triangle(index_format: u32, indices: u32, address: u64) -> Geometry {
        Geometry::Triangles {
            flags: 1, transform: 0, index_format, vertex_format: DXGI_FORMAT_R32G32B32_FLOAT.0 as u32,
            indices, vertices: 3, index_buffer: address, vertex_buffer: 0x20_000, vertex_stride: 16,
        }
    }

    #[test]
    fn native_bvh_accepts_standard_triangle_buffers_with_exact_spans() {
        assert_eq!(triangle_sizes(triangle(0, 0, 0)), Ok((44, 0, false)));
        assert_eq!(triangle_sizes(triangle(DXGI_FORMAT_R16_UINT.0 as u32, 3, 0x10_000)), Ok((44, 6, false)));
        assert_eq!(triangle_sizes(triangle(DXGI_FORMAT_R32_UINT.0 as u32, 3, 0x10_000)), Ok((44, 12, false)));
    }

    #[test]
    fn native_bvh_rejects_console_encoding_and_does_not_walk_invalid_buffers() {
        assert_eq!(triangle_sizes(triangle(MESHLET_INDEX_FORMAT, 3, 0x10_000)), Err(MESHLET));
        assert_eq!(triangle_sizes(triangle(DXGI_FORMAT_R32_UINT.0 as u32, 2, 0x10_000)), Err(INVALID));
        assert_eq!(triangle_sizes(triangle(DXGI_FORMAT_R32_UINT.0 as u32, 3, 0x10_001)), Err(INVALID));
        assert_eq!(span((1 << 40) - 4, 2, 4, 4, 4), None);
        assert_eq!(span(u64::MAX - 3, 2, 4, 4, 4), None);
    }

    #[test]
    fn native_bvh_never_counts_a_partial_blas_as_direct() {
        let desc = BuildDesc {
            dest: 0x20_000, source: 0, scratch: 0x40_000,
            inputs: super::super::Inputs { top: false, flags: 0, count: 2, pointers: false, descs: 0x60_000 },
        };
        let counts = classify(desc, Some(vec![triangle(0, 0, 0), triangle(MESHLET_INDEX_FORMAT, 3, 0x10_000)]));
        assert_eq!(counts.kinds[TRIANGLES], 0);
        assert_eq!(counts.kinds[MESHLET], 1);
        assert_eq!(counts.vertex_bytes, 0);
        assert_eq!(classify(desc, None).kinds[UNREADABLE], 1);
    }
}
