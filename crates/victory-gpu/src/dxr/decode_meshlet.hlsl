// SPDX-License-Identifier: Apache-2.0
// GPU form of the TuxBox meshlet and position decoder. See third_party/tuxbox-bvh.

cbuffer Layout : register(b0) {
    uint index_bytes;
    uint position_bytes;
    uint index_count;
    uint vertex_count;
    uint encoded_stride;
    uint position_format;
#if DXR_PAGED_SOURCE
    uint2 index_address;
    uint2 position_address;
    uint copy_base;
    uint copy_count;
    uint directory_pages;
    uint2 transform_address;
    uint transform_offset;
    uint index_format;
    uint2 original_blas;
#endif
};
#if DXR_PAGED_SOURCE
ByteAddressBuffer directory : register(t0);
#else
ByteAddressBuffer source_indices : register(t0);
ByteAddressBuffer source_positions : register(t1);
#endif
RWByteAddressBuffer indices : register(u0);
RWByteAddressBuffer positions : register(u1);
RWByteAddressBuffer status : register(u2);

static const uint PackedXYZ = 16;
static const uint FloatXYZ = 6;
static const uint IndexHeader = 12;
static const uint MeshletRecord = 16;
static const uint PositionHeader = 32;
static const uint InvalidIndex = 1;
static const uint InvalidPosition = 2;
static const uint InvalidTransform = 4;

bool fits(uint offset, uint length, uint capacity)
{
    return offset <= capacity && length <= capacity - offset;
}

#if DXR_PAGED_SOURCE
bool guest_word(uint2 base, uint offset, out uint word)
{
    word = 0;
    uint low = base.x + offset;
    uint high = base.y + uint(low < base.x);
    if (base.y > 255 || high > 255 || (low & 3) != 0)
        return false;
    uint guest_page = (high << 16) | (low >> 16);
    if (guest_page >= directory_pages)
        return false;
    uint2 entry = directory.Load2(guest_page * 8);
    uint copy = entry.x & 0x7fffffffu;
    if (copy == 0 || copy > copy_count || copy_base > 0xffffffffu - copy)
        return false;
    uint in_page = low & 0xffffu;
    if (entry.y > 0xffffffffu - in_page || (entry.y & 3) != 0)
        return false;
    RWByteAddressBuffer bytes = ResourceDescriptorHeap[NonUniformResourceIndex(copy_base + copy)];
    word = bytes.Load(entry.y + in_page);
    return true;
}
#endif

bool source_word(bool position, uint offset, out uint word)
{
#if DXR_PAGED_SOURCE
    return guest_word(position ? position_address : index_address, offset, word);
#else
    word = position ? source_positions.Load(offset) : source_indices.Load(offset);
    return true;
#endif
}

bool source_xyz(uint offset, out float3 xyz)
{
    uint x, y, z;
    bool ok_x = source_word(true, offset, x);
    bool ok_y = source_word(true, offset + 4, y);
    bool ok_z = source_word(true, offset + 8, z);
    xyz = asfloat(uint3(x,y,z));
    return ok_x && ok_y && ok_z;
}

uint decode_index(uint index)
{
#if DXR_PAGED_SOURCE
    if (index_format != 53) {
        uint vertex = index;
        if (index_format != 0) {
            uint width = index_format == 57 ? 2 : 4;
            if (index_format != 57 && index_format != 42)
                return InvalidIndex;
            uint prefix = index_address.x & 3u;
            uint offset = prefix + index * width;
            if ((prefix & (width - 1)) != 0 || !fits(offset, width, index_bytes))
                return InvalidIndex;
            uint raw;
            uint2 first = uint2(index_address.x & ~3u, index_address.y);
            if (!guest_word(first, offset & ~3u, raw))
                return InvalidIndex;
            vertex = width == 2 ? ((raw >> (8 * (offset & 3))) & 65535u) : raw;
        }
        if (vertex >= vertex_count)
            return InvalidIndex;
        indices.Store(index * 4, vertex);
        return 0;
    }
#endif
    if (index_bytes < IndexHeader || index_count == 0 || index_count > (64u << 18)
            || index_count % 3 != 0 || vertex_count == 0 || vertex_count > 65536)
        return InvalidIndex;
    uint header, encoded_triangles;
    if (!source_word(false, 0, header) || !source_word(false, 4, encoded_triangles))
        return InvalidIndex;
    uint meshlets = header & 0x1ffffu;
    uint triangles = index_count / 3;
    if ((header & 0x80000000u) == 0 || encoded_triangles != triangles)
        return InvalidIndex;

    uint table = IndexHeader + meshlets * MeshletRecord;
    uint lists = table + triangles * 4;
    if (lists > index_bytes)
        return InvalidIndex;
    uint code;
    if (!source_word(false, table + 4 * (index / 3), code))
        return InvalidIndex;
    uint meshlet = code >> 21;
    if (meshlet >= meshlets)
        return InvalidIndex;
    uint record_offset = IndexHeader + meshlet * MeshletRecord;
    uint record_low, record_high;
    if (!source_word(false, record_offset, record_low) || !source_word(false, record_offset + 4, record_high))
        return InvalidIndex;
    uint base = ((record_low << 2) & 0x10000u) | (record_high & 0xffffu);
    uint offset = lists + 2 * (base + ((code >> (7 * (index % 3))) & 0x7fu));
    if (!fits(offset, 2, index_bytes))
        return InvalidIndex;

    // The physical source buffer is padded to four bytes. The logical
    // limit above still excludes any index that would need that padding.
    uint packed;
    if (!source_word(false, offset & ~3u, packed))
        return InvalidIndex;
    uint vertex = (packed >> (8 * (offset & 3))) & 0xffffu;
    if (vertex >= vertex_count)
        return InvalidIndex;
    indices.Store(index * 4, vertex);
    return 0;
}

uint decode_position(uint vertex)
{
    uint stride = position_format == PackedXYZ ? encoded_stride & 0x3fffu : encoded_stride;
    uint width = position_format == PackedXYZ ? 8 : 12;
    uint header = position_format == PackedXYZ ? PositionHeader : 0;
    if ((position_format != FloatXYZ && position_format != PackedXYZ)
            || vertex_count == 0 || vertex_count > 65536 || stride < width
            || stride > 0x3fffu || (stride & 3) != 0)
        return InvalidPosition;
    uint offset = header + vertex * stride;
    if (!fits(offset, width, position_bytes))
        return InvalidPosition;
    float3 xyz;
    if (position_format == PackedXYZ) {
        uint low, high, order;
        float3 origin, scale;
        if (!source_word(true, offset, low) || !source_word(true, offset + 4, high)
                || !source_word(true, 12, order) || !source_xyz(0, origin) || !source_xyz(16, scale))
            return InvalidPosition;
        uint3 q = uint3(low >> 8, ((high & 0xffffu) << 8) | (low & 0xffu), high >> 16);
        if (!all(isfinite(origin)) || !all(isfinite(scale)))
            return InvalidPosition;
        precise float3 unpacked = float3(q) * scale + origin;
        xyz = order == 0 ? unpacked.zyx : (order == 1 ? unpacked.yzx : unpacked);
    } else if (!source_xyz(offset, xyz)) {
        return InvalidPosition;
    }
    if (!all(isfinite(xyz)))
        return InvalidPosition;
    positions.Store3(vertex * 12, asuint(xyz));
    return 0;
}

#if DXR_PAGED_SOURCE
[RootSignature("RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=19,b0), SRV(t0), UAV(u0), UAV(u1), UAV(u2)")]
#else
[RootSignature("RootConstants(num32BitConstants=6,b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), UAV(u2)")]
#endif
[numthreads(64, 1, 1)]
void main(uint3 thread : SV_DispatchThreadID)
{
    uint errors = 0;
    if (thread.x < index_count) {
        indices.Store(thread.x * 4, 0);
        errors |= decode_index(thread.x);
    }
    if (thread.x < vertex_count) {
        positions.Store3(thread.x * 12, uint3(0,0,0));
        errors |= decode_position(thread.x);
    }
#if DXR_PAGED_SOURCE
    if (thread.x == 0 && any(original_blas != 0)) {
        // Both forms of a version 6 bottom-level structure keep the size
        // word. Rehydration clears the packed flag. The expanded layout
        // checks use the header documented by TuxBox #536.
        uint header, nodes;
        if (guest_word(original_blas, 0, header) && guest_word(original_blas, 4, nodes)
                && (header & 0xffffu) == 6 && (header & 0x80000000u) != 0
                && nodes > 0 && nodes < (1u << 20)) {
            uint bytes = (nodes + 1) * 64;
            bool valid = (header & 0x01000000u) != 0;
            if (!valid && (header & 0x00f50000u) == 0) {
                uint leaves, boxes, root, leaves_at, remap;
                if (guest_word(original_blas, 12, leaves) && guest_word(original_blas, 40, boxes)
                        && guest_word(original_blas, 44, remap) && guest_word(original_blas, 48, root)
                        && guest_word(original_blas, 52, leaves_at)) {
                    uint root_kind = root & 7;
                    uint root_unit = root >> 3;
                    valid = remap == 0 && leaves_at >= 64 && (leaves_at & 63) == 0
                        && leaves_at <= bytes && leaves > 0 && leaves <= (bytes - leaves_at) / 64
                        && boxes >= leaves_at && boxes <= bytes && root_unit >= leaves_at / 64 && root_unit <= nodes
                        && (root_kind == 0 || root_kind == 4 || root_kind == 5);
                }
            }
            if (valid)
                status.Store(4, bytes);
        }
    }
    if (thread.x < 12 && any(transform_address != 0)) {
        uint word;
        uint offset = thread.x * 4;
        if (!guest_word(transform_address, offset, word) || !isfinite(asfloat(word))) {
            word = asuint(thread.x % 5 == 0 ? 1.0 : 0.0);
            errors |= InvalidTransform;
        }
        positions.Store(transform_offset + offset, word);
    }
#endif
    if (errors != 0) {
        uint previous;
        status.InterlockedOr(0, errors, previous);
    }
}
