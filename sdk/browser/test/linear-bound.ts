// The quadratic scans these tests guard against took about 2500 ms on 64 KiB;
// the linear ones take under 20 ms. 200 ms failed on a cold run of a loaded
// machine, so the bound sits between the two with room for either.
export const LINEAR_BOUND_MS = 1000;
