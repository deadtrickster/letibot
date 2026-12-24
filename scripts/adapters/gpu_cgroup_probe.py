#!/usr/bin/env python3
"""Is CUDA memory charged to this process's memory cgroup? On unified-memory boxes (GB10) it decides
whether a cgroup MemoryMax fences GPU allocations. Run under a small cap, e.g.

    systemd-run --user --scope -p MemoryMax=4G -p MemorySwapMax=0 -- choom -n 1000 -- python gpu_cgroup_probe.py 8

It allocates 1 GiB CUDA tensors up to N GiB. Killed before N: charged (the cap fences the GPU).
Prints "survived N GiB": not charged, and only PyTorch's own memory fraction fences the GPU.
"""
import sys

import torch

n = int(sys.argv[1]) if len(sys.argv) > 1 else 8
held = []
for i in range(n):
    held.append(torch.empty(1 << 30, dtype=torch.uint8, device="cuda").fill_(1))
    torch.cuda.synchronize()
    print(f"allocated {i + 1} GiB", flush=True)
print(f"survived {n} GiB")
