struct Probe {
    float3 origin;
    float tmin;
    float direction_z;
    float extent;
    uint mask;
    uint flags;
};

struct Answer {
    uint hit;
    uint instance_id;
    uint geometry_id;
    uint primitive_id;
    uint distance;
    uint weight1;
    uint weight2;
    uint front;
};

RaytracingAccelerationStructure scene : register(t0);
StructuredBuffer<Probe> probes : register(t1);
RWStructuredBuffer<Answer> answers : register(u0);

[RootSignature("SRV(t0), SRV(t1), UAV(u0)")]
[numthreads(1, 1, 1)]
void main(uint3 thread : SV_DispatchThreadID)
{
    Probe input = probes[thread.x];
    RayDesc ray;
    ray.Origin = input.origin;
    ray.TMin = input.tmin;
    ray.Direction = float3(0.0, 0.0, input.direction_z);
    ray.TMax = input.extent;

    RayQuery<RAY_FLAG_NONE> query;
    query.TraceRayInline(scene, input.flags, input.mask, ray);
    while (query.Proceed()) {
        if (query.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE &&
            query.CandidateInstanceID() == 11 &&
            query.CandidateTriangleBarycentrics().y >= 0.5) {
#ifndef PROBE_MATERIAL_NEGATIVE
            query.CommitNonOpaqueTriangleHit();
#endif
        }
    }

    Answer answer = (Answer)0;
    if (query.CommittedStatus() == COMMITTED_TRIANGLE_HIT) {
        answer.hit = 1;
        answer.instance_id = query.CommittedInstanceID();
        answer.geometry_id = query.CommittedGeometryIndex();
        answer.primitive_id = query.CommittedPrimitiveIndex();
        answer.distance = asuint(query.CommittedRayT());
        float2 barycentrics = query.CommittedTriangleBarycentrics();
        answer.weight1 = asuint(barycentrics.x);
        answer.weight2 = asuint(barycentrics.y);
        answer.front = query.CommittedTriangleFrontFace() ? 1 : 0;
    }
    answers[thread.x] = answer;
}
