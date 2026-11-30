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
bool load_guest(uint offset, out uint4 value)
{
    value = 0;
    uint low = guest_instances.x + offset;
    uint high = guest_instances.y + uint(low < guest_instances.x);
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
#endif

bool less_address(uint2 a, uint2 b)
{
    return a.y < b.y || (a.y == b.y && a.x < b.x);
}

bool rebind(uint2 guest, out uint2 host, out bool unverified)
{
    host = uint2(0, 0);
    unverified = false;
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
    bool matched = rebind(tail.zw, native_address, unverified);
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
    }
#endif
    native_instances.Store4(start, x);
    native_instances.Store4(start + 16, y);
    native_instances.Store4(start + 32, z);
    native_instances.Store2(start + 48, tail.xy);
    native_instances.Store2(start + 56, native_address);
}
