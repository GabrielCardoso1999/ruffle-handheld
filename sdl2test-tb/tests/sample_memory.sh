#!/bin/sh
# Run on Trimui: sh sample_memory.sh GAME_PID [samples=120] [interval_seconds=5]
# Driver GPU bytes are global. RSS excludes some GPU allocations.
set -eu
pid=${1:?Provide the game process ID}
samples=${2:-120}
interval=${3:-5}
case "$pid:$samples:$interval" in *[!0-9:]*) echo 'Arguments must be unsigned integers' >&2; exit 2;; esac
n=0
while [ "$n" -lt "$samples" ] && [ -r "/proc/$pid/status" ]; do
    seconds=$(date +%s)
    rss=$(awk '/^VmRSS:/ {print $2}' "/proc/$pid/status" 2>/dev/null || true)
    available=$(awk '/^MemAvailable:/ {print $2}' /proc/meminfo)
    shmem=$(awk '/^Shmem:/ {print $2}' /proc/meminfo)
    gpu=unavailable
    if [ -r /sys/kernel/debug/pvr/driver_stats ]; then
        gpu=$(awk '$1 == "MemoryUsageAllocGPUMemUMA" {print $2}' /sys/kernel/debug/pvr/driver_stats)
    fi
    [ -n "$rss" ] || break
    printf 'MEMORYSAMPLE seconds=%s pid=%s rss_KiB=%s available_KiB=%s shmem_KiB=%s driver_gpu_bytes=%s\n' "$seconds" "$pid" "$rss" "$available" "$shmem" "$gpu"
    n=$((n + 1))
    sleep "$interval"
done
