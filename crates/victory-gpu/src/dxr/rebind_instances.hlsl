// Convert guest BLAS references while preserving DXR instance order and
// metadata. The address table is sorted by unsigned guest GPU address.

cbuffer Layout : register(b0) {
    uint instance_count;
    uint mapping_count;
#if DXR_INSTANCE_PAGED
    uint2 guest_instances;
    uint copy_base;
    uint copy_count;
    uint directory_pages;
    uint request_capacity;
#endif
};

ByteAddressBuffer source_instances : register(t0);
ByteAddressBuffer mapping : register(t1);
RWByteAddressBuffer native_instances : register(u0);
RWByteAddressBuffer status : register(u1);
#if DXR_INSTANCE_PAGED
RWByteAddressBuffer requests : register(u2);
#endif

#if DXR_INSTANCE_PAGED
bool load_guest_at(uint2 base, uint offset, out uint4 value)
{
    value = 0;
    uint low = base.x + offset;
    uint high = base.y + uint(low < base.x);
    uint page = (high << 16) | (low >> 16);
    if (high > 255 || page >= directory_pages || (low & 15u) != 0)
        return false;
    uint2 entry = source_instances.Load2(8 * page);
    uint copy = entry.x & 0x7fffffffu;
    uint within = low & 0xffffu;
    if (copy == 0 || copy > copy_count || copy_base > 0xffffffffu - copy
            || entry.y > 0xffffffffu - within || (entry.y & 3u) != 0)
        return false;
    RWByteAddressBuffer data = ResourceDescriptorHeap[NonUniformResourceIndex(copy_base + copy)];
    uint bytes;
    data.GetDimensions(bytes);
    uint at = entry.y + within;
    if (at > bytes || bytes - at < 16)
        return false;
    value = data.Load4(at);
    return true;
}

bool load_guest(uint offset, out uint4 value)
{
    return load_guest_at(guest_instances, offset, value);
}

#if DXR_HEADER_CENSUS
// Count header observations for provisional references. This never changes
// the accepted range or whether a scene can be used by the renderer.
uint header_class(uint2 address, out uint reason, out bool updatable)
{
    reason = 0;
    updatable = false;
    uint4 first;
    if (!load_guest_at(address, 0, first))
        return 0;
    uint flags = first.x;
    uint nodes = first.y;
    uint leaves = first.w;
    if (all(first == 0))
        return 1;
    if ((flags & 0xffffu) != 6 || (flags & 0x80000000u) == 0) {
        reason = 1;
        return 1;
    }
    if (nodes == 0 || nodes >= (1u << 18) || leaves == 0 || leaves > nodes) {
        reason = 2;
        return 1;
    }
    updatable = (flags & 0x00040000u) != 0;
    if ((flags & 0x00010000u) != 0) {
        reason = 4;
        return 1;
    }
    if ((flags & 0x00f00000u) != 0) {
        reason = 5;
        return 1;
    }
    if ((flags & 0x01000000u) != 0) {
        if (updatable) {
            reason = 3;
            return 1;
        }
        return 2;
    }

    uint4 layout, terminal;
    if (!load_guest_at(address, 32, layout) || !load_guest_at(address, 48, terminal))
        return 0;
    uint bytes = (nodes + 1) * 64;
    uint boxes = layout.z;
    uint remap = layout.w;
    if (remap != 0) {
        reason = 6;
        return 1;
    }
    uint root_kind = terminal.x & 7;
    uint root_unit = terminal.x >> 3;
    uint leaves_at = terminal.y;
    bool valid = leaves_at >= 64 && (leaves_at & 63) == 0
        && leaves_at <= bytes && leaves <= (bytes - leaves_at) / 64
        && boxes >= leaves_at && boxes <= bytes && root_unit >= leaves_at / 64
        && root_unit <= nodes && (root_kind == 0 || root_kind == 4 || root_kind == 5);
    reason = 7;
    return valid ? 3 : 1;
}

[RootSignature("RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=8,b0), SRV(t0), SRV(t1), UAV(u1)")]
[numthreads(64, 1, 1)]
void inspect_compact(uint3 thread : SV_DispatchThreadID)
{
    if (thread.x >= instance_count)
        return;
    if (thread.x == 0)
        status.Store4(0, uint4(0, 0, 0, 0));
    uint2 destination = mapping.Load2(thread.x * 8);
    uint reason;
    bool updatable;
    uint kind = header_class(destination, reason, updatable);
    uint4 first;
    uint bytes = 0;
    if (kind == 3 && load_guest_at(destination, 0, first))
        bytes = (first.y + 1) * 64;
    status.Store4(16 + thread.x * 16, uint4(kind, bytes, reason, uint(updatable)));
}
#endif
#endif

bool less_address(uint2 a, uint2 b)
{
    return a.y < b.y || (a.y == b.y && a.x < b.x);
}

bool rebind(uint2 guest, out uint2 host, out bool unverified, out uint slot)
{
    host = uint2(0, 0);
    unverified = false;
    slot = 0;
    if (all(guest == 0))
        return true;
    uint first = 0;
    uint end = mapping_count;
    while (first < end) {
        uint row = first + (end - first) / 2;
        uint4 entry = mapping.Load4(16 * row);
        if (all(entry.xy == guest)) {
#if DXR_INSTANCE_PAGED
            unverified = (entry.z & 1) != 0;
            entry.z &= ~1u;
#endif
            if (all(entry.zw == 0) || (entry.z & 255) != 0)
                return false;
            host = entry.zw;
            slot = row;
            return true;
        }
        if (less_address(entry.xy, guest))
            first = row + 1;
        else
            end = row;
    }
    return false;
}

#if DXR_INSTANCE_PAGED
[RootSignature("RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=8,b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), UAV(u2)")]
#else
[RootSignature("RootConstants(num32BitConstants=2,b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)")]
#endif
[numthreads(64, 1, 1)]
void main(uint3 thread : SV_DispatchThreadID)
{
    if (thread.x >= instance_count)
        return;
    uint start = 64 * thread.x;
    uint4 x,y,z,tail;
    bool valid = true;
#if DXR_INSTANCE_PAGED
    bool a = load_guest(start, x);
    bool b = load_guest(start + 16, y);
    bool c = load_guest(start + 32, z);
    bool d = load_guest(start + 48, tail);
    uint flags = tail.y >> 24;
    valid = a && b && c && d && all(isfinite(asfloat(x))) && all(isfinite(asfloat(y)))
        && all(isfinite(asfloat(z))) && (flags & ~15u) == 0 && (flags & 12u) != 12u;
#else
    x = source_instances.Load4(start);
    y = source_instances.Load4(start + 16);
    z = source_instances.Load4(start + 32);
    tail = source_instances.Load4(start + 48);
#endif
    uint2 native_address;
    bool unverified;
    uint slot;
    bool matched = rebind(tail.zw, native_address, unverified, slot);
    if (!valid) {
        x = uint4(0x3f800000,0,0,0);
        y = uint4(0,0x3f800000,0,0);
        z = uint4(0,0,0x3f800000,0);
        tail = 0;
        native_address = 0;
    }
    if (!valid || !matched) {
        uint previous;
        status.InterlockedAdd(0, 1, previous);
#if DXR_INSTANCE_PAGED
        if (previous < request_capacity) {
            bool guest_key = valid && tail.w <= 255 && (tail.z & 255u) == 0;
            requests.Store2(previous * 8, guest_key ? tail.zw : uint2(0,0));
        }
#endif
    }
#if DXR_INSTANCE_PAGED
    else if (any(native_address != 0)) {
        uint previous;
        // With at most 65,535 instances the two counters fit without carry.
        status.InterlockedAdd(4, 1 + (uint(unverified) << 16), previous);
#if DXR_HEADER_CENSUS
        status.InterlockedOr(48 + 4 * (slot >> 5), 1u << (slot & 31), previous);
        if (unverified) {
            uint reason;
            bool updatable;
            uint kind = header_class(tail.zw, reason, updatable);
            uint count = 1 + (uint(kind == 3 && updatable) << 16);
            status.InterlockedAdd(16 + 4 * kind, count, previous);
            if (kind == 1)
                status.InterlockedAdd(32 + 4 * (reason >> 1), 1u << (16 * (reason & 1)), previous);
        }
#endif
    }
#endif
    native_instances.Store4(start, x);
    native_instances.Store4(start + 16, y);
    native_instances.Store4(start + 32, z);
    native_instances.Store2(start + 48, tail.xy);
    native_instances.Store2(start + 56, native_address);
}
