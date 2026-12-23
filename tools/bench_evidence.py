#!/usr/bin/env python3
"""Reproducible release benchmark sweep for Ferrix upscaler backends.

Builds release `cube` without and with `--features metalfx` (on macOS), probes
upscaler capabilities via `--probe-upscalers --json`, and runs warm-up + measured
`--bench-frames --json` sweeps at identical display resolutions across:

- Native rendering (no upscaler)
- `--upscale` (portable WGSL bicubic)
- `--upscale-linear` (portable WGSL bilinear)
- `--temporal` (visibility + portable WGSL temporal reconstruction)
- `--metalfx` (Apple MetalFX spatial, macOS `--features metalfx`)
- `--temporal --metalfx` (visibility + Apple MetalFX temporal, macOS `--features metalfx`)

Only real measured GPU frame timings emitted by the release binary are recorded.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import platform
import statistics
import subprocess
import sys
import time
from pathlib import Path
from typing import Any


REPO_ROOT = Path(__file__).resolve().parent.parent


def run_cmd(
    cmd: list[str],
    *,
    cwd: Path = REPO_ROOT,
    check: bool = True,
    timeout: int = 300,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=str(cwd),
        text=True,
        capture_output=True,
        check=check,
        timeout=timeout,
    )


def collect_host_metadata() -> dict[str, Any]:
    meta: dict[str, Any] = {
        "timestamp_utc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platform": platform.platform(),
        "system": platform.system(),
        "machine": platform.machine(),
    }
    try:
        meta["git_commit"] = run_cmd(["git", "rev-parse", "--short", "HEAD"]).stdout.strip()
    except subprocess.SubprocessError:
        meta["git_commit"] = "unknown"
    try:
        meta["rustc_version"] = run_cmd(["rustc", "--version"]).stdout.strip()
    except subprocess.SubprocessError:
        meta["rustc_version"] = "unknown"

    if platform.system() == "Darwin":
        try:
            sw = run_cmd(["sw_vers"]).stdout.strip().splitlines()
            meta["macos"] = dict(
                line.split(":", 1) for line in sw if ":" in line
            )
            meta["macos"] = {k.strip(): v.strip() for k, v in meta["macos"].items()}
        except subprocess.SubprocessError:
            pass
        try:
            hw = run_cmd(
                ["system_profiler", "SPHardwareDataType", "SPDisplaysDataType"]
            ).stdout
            for key, prefix in [
                ("model_name", "Model Name:"),
                ("model_identifier", "Model Identifier:"),
                ("chip", "Chip:"),
                ("memory", "Memory:"),
                ("metal_support", "Metal Support:"),
                ("display_resolution", "Resolution:"),
            ]:
                for line in hw.splitlines():
                    stripped = line.strip()
                    if stripped.startswith(prefix):
                        meta[key] = stripped.split(":", 1)[1].strip()
                        break
            gpu_cores = []
            for line in hw.splitlines():
                stripped = line.strip()
                if stripped.startswith("Total Number of Cores:"):
                    gpu_cores.append(stripped.split(":", 1)[1].strip())
            if len(gpu_cores) >= 1:
                meta["cpu_cores"] = gpu_cores[0]
            if len(gpu_cores) >= 2:
                meta["gpu_cores"] = gpu_cores[1]
        except subprocess.SubprocessError:
            pass
    return meta


def build_cube(metalfx: bool, dry_run: bool) -> Path:
    cmd = ["cargo", "build", "--release", "--locked", "-p", "cube"]
    if metalfx:
        cmd.extend(["--features", "metalfx"])
    print(f"[build] {' '.join(cmd)}", flush=True)
    if not dry_run:
        proc = run_cmd(cmd, check=False, timeout=600)
        if proc.returncode != 0:
            sys.stderr.write(proc.stdout)
            sys.stderr.write(proc.stderr)
            raise SystemExit(f"Build failed ({proc.returncode}): {' '.join(cmd)}")
    exe = "cube.exe" if platform.system() == "Windows" else "cube"
    return REPO_ROOT / "target" / "release" / exe


def run_probe(binary: Path, dry_run: bool) -> dict[str, Any]:
    cmd = [str(binary), "--probe-upscalers", "--json"]
    print(f"[probe] {' '.join(cmd)}", flush=True)
    if dry_run:
        return {"dry_run": True}
    proc = run_cmd(cmd, check=False, timeout=60)
    if proc.returncode != 0:
        sys.stderr.write(proc.stdout)
        sys.stderr.write(proc.stderr)
        raise SystemExit(f"Probe failed ({proc.returncode})")
    for line in reversed(proc.stdout.splitlines()):
        stripped = line.strip()
        if stripped.startswith("{") and stripped.endswith("}"):
            return json.loads(stripped)
    raise SystemExit(f"No JSON output from probe:\n{proc.stdout}")


def parse_bench_json(stdout: str) -> dict[str, Any]:
    for line in stdout.splitlines():
        if line.startswith("BENCH_JSON: "):
            return json.loads(line[len("BENCH_JSON: ") :])
    raise RuntimeError(f"Missing BENCH_JSON line in cube output:\n{stdout}")


def run_scenario(
    binary: Path,
    name: str,
    extra_args: list[str],
    *,
    size: str,
    repeats: int,
    dry_run: bool,
) -> dict[str, Any]:
    cmd = [str(binary), "--bench-frames", "--json", "--size", size, *extra_args]
    print(f"[bench:{name}] {' '.join(cmd)}", flush=True)
    if dry_run:
        return {"scenario": name, "args": extra_args, "dry_run": True}

    runs: list[dict[str, Any]] = []
    for idx in range(repeats):
        proc = run_cmd(cmd, check=False, timeout=180)
        if proc.returncode != 0:
            sys.stderr.write(proc.stdout)
            sys.stderr.write(proc.stderr)
            raise RuntimeError(
                f"Benchmark '{name}' run {idx + 1} failed with code {proc.returncode}"
            )
        parsed = parse_bench_json(proc.stdout)
        runs.append(parsed)
        print(
            f"  run {idx + 1}/{repeats}: {parsed['upscaler_active']} "
            f"{parsed['render_size'][0]}x{parsed['render_size'][1]} -> "
            f"{parsed['display_size'][0]}x{parsed['display_size'][1]} "
            f"({parsed['present_mode']}) | "
            f"{parsed['avg_fps']:.1f} FPS | 1% low {parsed['low_1pct_fps']:.1f} FPS | "
            f"p99 {parsed['p99_ms']:.3f} ms",
            flush=True,
        )
        time.sleep(0.5)

    # Pick the median run by avg_fps as representative, while retaining all raw runs.
    ordered = sorted(runs, key=lambda r: r["avg_fps"])
    rep = ordered[len(ordered) // 2]
    return {
        "scenario": name,
        "args": extra_args,
        "repeats": repeats,
        "representative": rep,
        "median_avg_fps": round(statistics.median(r["avg_fps"] for r in runs), 3),
        "median_low_1pct_fps": round(statistics.median(r["low_1pct_fps"] for r in runs), 3),
        "median_p99_ms": round(statistics.median(r["p99_ms"] for r in runs), 4),
        "runs": runs,
    }


def format_markdown_table(title: str, entries: list[dict[str, Any]]) -> str:
    lines = [
        f"### {title}",
        "",
        "| Mode | Active Upscaler | Preset | Render | Display | Present Mode | Avg FPS | 1% Low FPS | Avg (ms) | p99 (ms) |",
        "| --- | --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: |",
    ]
    for entry in entries:
        rep = entry["representative"]
        rw, rh = rep["render_size"]
        dw, dh = rep["display_size"]
        lines.append(
            f"| {entry['scenario']} | `{rep['upscaler_active']}` | `{rep['quality_preset']}` | "
            f"{rw}x{rh} | {dw}x{dh} | `{rep['present_mode']}` | "
            f"{rep['avg_fps']:.1f} | {rep['low_1pct_fps']:.1f} | "
            f"{rep['avg_ms']:.3f} | {rep['p99_ms']:.3f} |"
        )
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--size",
        default="960x640",
        help="Logical window size WxH passed to cube (default: 960x640)",
    )
    parser.add_argument(
        "--repeats",
        type=int,
        default=1,
        help="Measured repeats per scenario (default: 1)",
    )
    parser.add_argument(
        "--include-presets",
        action="store_true",
        help="Also sweep QualityPreset modes (performance/balanced/quality/ultra-quality/native-aa)",
    )
    parser.add_argument(
        "--include-vsync",
        action="store_true",
        help="Also run VSync-capped (AutoVsync) sweep alongside uncapped sweep",
    )
    parser.add_argument(
        "--skip-metalfx",
        action="store_true",
        help="Skip building/running the macOS --features metalfx sweep",
    )
    parser.add_argument(
        "--json-out",
        type=Path,
        default=None,
        help="Write raw measured JSON results to this file",
    )
    parser.add_argument(
        "--markdown-out",
        type=Path,
        default=None,
        help="Write markdown summary tables to this file",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print planned build/benchmark commands without executing them",
    )
    args = parser.parse_args()

    if args.repeats < 1:
        raise SystemExit("--repeats must be >= 1")

    is_macos = platform.system() == "Darwin"
    run_metalfx = is_macos and not args.skip_metalfx

    host = collect_host_metadata()
    uncapped_results: list[dict[str, Any]] = []
    vsync_results: list[dict[str, Any]] = []
    preset_results: list[dict[str, Any]] = []

    # 1. Portable release build (without --features metalfx)
    portable_bin = build_cube(metalfx=False, dry_run=args.dry_run)
    portable_probe = run_probe(portable_bin, dry_run=args.dry_run)

    portable_cases = [
        ("Native (Forward MSAA)", []),
        ("Portable Cubic (`--upscale`)", ["--upscale"]),
        ("Portable Linear (`--upscale-linear`)", ["--upscale-linear"]),
        ("Portable Temporal (`--temporal`)", ["--temporal"]),
    ]

    for label, flags in portable_cases:
        uncapped_results.append(
            run_scenario(
                portable_bin,
                label,
                ["--uncapped", *flags],
                size=args.size,
                repeats=args.repeats,
                dry_run=args.dry_run,
            )
        )

    if args.include_vsync:
        for label, flags in portable_cases:
            vsync_results.append(
                run_scenario(
                    portable_bin,
                    label,
                    flags,
                    size=args.size,
                    repeats=args.repeats,
                    dry_run=args.dry_run,
                )
            )

    # 2. macOS MetalFX release build (--features metalfx)
    metalfx_probe: dict[str, Any] | None = None
    if run_metalfx:
        metalfx_bin = build_cube(metalfx=True, dry_run=args.dry_run)
        metalfx_probe = run_probe(metalfx_bin, dry_run=args.dry_run)

        metalfx_cases = [
            ("MetalFX Spatial (`--metalfx`)", ["--metalfx"]),
            ("MetalFX Temporal (`--temporal --metalfx`)", ["--temporal", "--metalfx"]),
        ]
        for label, flags in metalfx_cases:
            uncapped_results.append(
                run_scenario(
                    metalfx_bin,
                    label,
                    ["--uncapped", *flags],
                    size=args.size,
                    repeats=args.repeats,
                    dry_run=args.dry_run,
                )
            )
        if args.include_vsync:
            for label, flags in metalfx_cases:
                vsync_results.append(
                    run_scenario(
                        metalfx_bin,
                        label,
                        flags,
                        size=args.size,
                        repeats=args.repeats,
                        dry_run=args.dry_run,
                    )
                )
        if args.include_presets:
            for preset in [
                "performance",
                "balanced",
                "quality",
                "ultra-quality",
                "native-aa",
            ]:
                preset_results.append(
                    run_scenario(
                        metalfx_bin,
                        f"MetalFX Spatial ({preset})",
                        ["--uncapped", "--metalfx", "--quality", preset],
                        size=args.size,
                        repeats=args.repeats,
                        dry_run=args.dry_run,
                    )
                )
    elif args.include_presets:
        for preset in [
            "performance",
            "balanced",
            "quality",
            "ultra-quality",
            "native-aa",
        ]:
            preset_results.append(
                run_scenario(
                    portable_bin,
                    f"Portable Cubic ({preset})",
                    ["--uncapped", "--upscale", "--quality", preset],
                    size=args.size,
                    repeats=args.repeats,
                    dry_run=args.dry_run,
                )
            )

    payload = {
        "host": host,
        "window_logical_size": args.size,
        "repeats": args.repeats,
        "probe_portable": portable_probe,
        "probe_metalfx": metalfx_probe,
        "uncapped": uncapped_results,
        "vsync": vsync_results,
        "presets": preset_results,
    }

    if args.json_out is not None and not args.dry_run:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        print(f"[saved] {args.json_out}", flush=True)

    if not args.dry_run:
        md_sections = [format_markdown_table("Uncapped Sweep (AutoNoVsync)", uncapped_results)]
        if vsync_results:
            md_sections.append(format_markdown_table("VSync Sweep (AutoVsync)", vsync_results))
        if preset_results:
            md_sections.append(format_markdown_table("Quality Preset Sweep (AutoNoVsync)", preset_results))
        md_text = "\n".join(md_sections)
        if args.markdown_out is not None:
            args.markdown_out.parent.mkdir(parents=True, exist_ok=True)
            args.markdown_out.write_text(md_text, encoding="utf-8")
            print(f"[saved] {args.markdown_out}", flush=True)
        else:
            print("\n" + md_text, flush=True)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
