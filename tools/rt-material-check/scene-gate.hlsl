struct SceneProof {
    uint actual_generation;
    uint required_generation;
    uint available_mask;
    uint required_mask;
};

StructuredBuffer<SceneProof> scenes : register(t0);
RWByteAddressBuffer predicate : register(u0);

[RootSignature("SRV(t0), UAV(u0)")]
[numthreads(1, 1, 1)]
void main(uint3 thread : SV_DispatchThreadID)
{
    bool eligible = true;
    for (uint slot = 0; slot < 3; ++slot) {
        SceneProof input = scenes[3 * thread.x + slot];
        eligible = eligible && input.actual_generation != 0
            && input.actual_generation == input.required_generation
            && (input.available_mask & input.required_mask) == input.required_mask;
    }
    predicate.Store2(8 * thread.x, uint2(uint(eligible), 0));
}
