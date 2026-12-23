# cache_latency

A small program that measures how long a processor waits for data in its caches and in memory, and the clock it really runs at. Programs that
work on small blocks, such as [hesjc](https://github.com/exonb/hesjc), depend on both, and they differ between computers and between a
virtual machine and its host.

It has no dependencies, and no other crate uses it.

## Build and run

```bash
cargo build --release -p cache_latency
target/release/cache_latency > latency.csv
```

It takes less than a minute, uses one thread and about 270 MB of memory, and runs on x86-64 and 64-bit ARM. Run it on an idle computer. On Linux,
`taskset -c 5 target/release/cache_latency` keeps it on one core.

## Output

The clock is written to the standard error, the table to the standard output:

| column | meaning |
|---|---|
| `kb` | size of the data that is read |
| `ns_min` | nanoseconds per read, the fastest of seven runs |
| `ns_median` | the median of the seven runs; far above `ns_min` when other programs use the cache |
| `cycles` | `ns_min` in cycles of the effective clock |

Example, AMD Ryzen 9 7900X (32 KB, 1 MB and 2 × 32 MB of cache), Windows:

```
effective clock: 5.43 GHz
kb,ns_min,ns_median,cycles
16,0.92,0.92,5
32,0.95,0.95,5
128,3.00,3.44,16
256,3.14,3.45,17
512,3.45,3.46,19
1024,5.02,5.04,27
2048,11.22,11.37,61
4096,11.71,11.84,64
8192,16.02,20.95,87
16384,19.02,34.47,103
32768,33.37,60.90,181
65536,67.85,76.37,368
131072,93.75,96.16,509
262144,99.41,99.65,540
```

The latency rises in steps where the data no longer fit into a cache.

## How to read it

- **Clock below the nominal value on an idle computer:** the processor is throttled. Look at the power plan of the system, on a virtual machine
  that of the host, and at the energy settings of the BIOS.
- **Smallest sizes at about 4 to 5 cycles:** the first cache is as fast as it should be, and a high value in nanoseconds comes from
  the clock alone.
- **Larger sizes:** the last cache and the memory have clocks of their own, so compare nanoseconds there, not cycles.
- **Cost of a virtual machine:** run the program on the host and in the guest of the same computer. Two different computers
  also differ in processor and memory.

## Method

Every cache line of the data holds the index of another one, and together they form a single cycle in random order. Each read
needs the result of the one before, so reads cannot overlap, and the order cannot be predicted. Memory is used in pages of the normal size;
for large data the time includes finding the page. The clock comes from a chain of additions in which each waits for the
one before and takes one cycle.
