#!/usr/bin/env python3
"""
csi_heatmap.py — Heatmap of CSI amplitude / phase / amplitude-variance /
turbulence (std/mean) over time × subcarrier, plus single-row panels for the
per-packet turbulence and its rolling variance.

Input:  CSV file, serial port, or stdin pipe.
Output: stacked matplotlib panels (amplitude, phase, rolling variance,
rolling turbulence, and/or the per-packet turbulence views).

Examples:
    python csi_heatmap.py csi_data.csv
    python csi_heatmap.py --csv csi_data.csv --display amplitude variance
    python csi_heatmap.py csi_data.csv --display amplitude turbulence --turbulence-window 30
    python csi_heatmap.py run1.csv run2.csv run3.csv --display amplitude turbulence
    python csi_heatmap.py motion.csv --display amplitude packet-turbulence
    python csi_heatmap.py motion.csv --display packet-turbulence-variance --packet-variance-window 40
    python csi_heatmap.py --live /dev/ttyACM1 --subcarrier-range 10:50
    idf.py monitor | python csi_heatmap.py --stdin --csi-column 25 --live

Optional outlier removal (--hampel) runs at ingest, before any panel or rolling
statistic is computed.  See filters.py for the details.
    python csi_heatmap.py motion.csv --hampel
    python csi_heatmap.py motion.csv --hampel --hampel-window 15 --hampel-threshold 3
"""

from __future__ import annotations

import sys
import argparse
import csv
import math
import time
import collections
from pathlib import Path
from typing import Iterator

import numpy as np
import matplotlib
import matplotlib.pyplot as plt

from filters import add_hampel_arguments, build_hampel_filters, hampel_label

try:
    import serial as pyserial
except ImportError:
    pyserial = None


# ═══════════════════════════════════════════════════════════════════════════
# CLI
# ═══════════════════════════════════════════════════════════════════════════


def parse_args():
    p = argparse.ArgumentParser(
        description="CSI heatmap (amplitude / phase / amplitude-variance / turbulence)."
    )

    # Input
    p.add_argument(
        "input",
        nargs="*",
        help="One or more CSV paths, or a serial port (omit when using --stdin). "
        "Multiple .csv files render a side-by-side comparison grid (static only).",
    )
    p.add_argument(
        "--csv",
        default=None,
        metavar="FILE",
        help="Explicit CSV path (backwards-compat alias)",
    )
    p.add_argument(
        "--stdin", action="store_true", help="Read lines from stdin (pipe mode)"
    )
    p.add_argument(
        "--live",
        action="store_true",
        help="Force live (streaming) mode even for a .csv input",
    )

    # Serial
    p.add_argument("--baud", type=int, default=115200)
    p.add_argument("--serial-timeout", type=float, default=1.0)

    # Parsing
    p.add_argument(
        "--csi-column",
        type=int,
        default=25,
        help="Comma-separated column holding the CSI blob",
    )
    p.add_argument(
        "--no-brackets", action="store_true", help="CSI blob is already bracket-free"
    )
    p.add_argument(
        "--timestamp-column",
        type=int,
        default=-1,
        help="Timestamp column index in CSV (default: last)",
    )

    # Outlier filtering — applied at ingest, i.e. before any analysis below.
    add_hampel_arguments(p)

    # Display
    p.add_argument(
        "--display",
        nargs="+",
        choices=[
            "amplitude",
            "phase",
            "variance",
            "turbulence",
            "packet-turbulence",
            "packet-turbulence-variance",
        ],
        default=["amplitude", "phase"],
        help="Panels to show. 'variance' = rolling variance of amplitude, "
        "'turbulence' = rolling std/mean of amplitude, "
        "'packet-turbulence' = per-packet std/mean across the subcarriers "
        "listed in --packet-subcarriers, "
        "'packet-turbulence-variance' = rolling variance of that per-packet "
        "turbulence (window from --packet-variance-window)",
    )
    p.add_argument(
        "--variance-window",
        type=int,
        default=20,
        help="Window (packets) used for rolling variance (default 20)",
    )
    p.add_argument(
        "--turbulence-window",
        type=int,
        default=20,
        help="Window (packets) used for rolling turbulence (default 20)",
    )
    p.add_argument(
        "--packet-subcarriers",
        default="4,8,13,18,23,28,36,41,46,51,56,60",
        metavar="LO,HI,...",
        help="Comma-separated subcarrier indices used by 'packet-turbulence' "
        "(default 4,8,13,18,23,28,36,41,46,51,56,60)",
    )
    p.add_argument(
        "--packet-variance-window",
        type=int,
        default=20,
        help="Window (packets) used for the rolling variance of the "
        "per-packet turbulence in 'packet-turbulence-variance' (default 20)",
    )

    p.add_argument(
        "--time-window",
        type=float,
        default=15.0,
        help="Live view length in seconds (default 15)",
    )
    p.add_argument(
        "--max-packets",
        type=int,
        default=0,
        help="Static CSV: stop after N packets (0 = all)",
    )
    p.add_argument(
        "--render-rate",
        type=float,
        default=10.0,
        help="Live refresh rate Hz (default 10)",
    )

    p.add_argument(
        "--subcarrier-range",
        default=None,
        metavar="LO:HI",
        help="Restrict subcarriers to [lo, hi] inclusive",
    )

    p.add_argument("--amplitude-colormap", default="plasma")
    p.add_argument("--phase-colormap", default="twilight")
    p.add_argument("--variance-colormap", default="inferno")
    p.add_argument("--turbulence-colormap", default="magma")
    p.add_argument("--packet-turbulence-colormap", default="magma")
    p.add_argument("--packet-variance-colormap", default="inferno")
    p.add_argument("--vmin-amp", type=float, default=None)
    p.add_argument("--vmax-amp", type=float, default=None)
    p.add_argument("--vmin-phase", type=float, default=-math.pi)
    p.add_argument("--vmax-phase", type=float, default=math.pi)
    p.add_argument("--vmin-var", type=float, default=None)
    p.add_argument("--vmax-var", type=float, default=None)
    p.add_argument("--vmin-turb", type=float, default=None)
    p.add_argument("--vmax-turb", type=float, default=None)
    p.add_argument("--vmin-pkt", type=float, default=None)
    p.add_argument("--vmax-pkt", type=float, default=None)
    p.add_argument("--vmin-pktvar", type=float, default=None)
    p.add_argument("--vmax-pktvar", type=float, default=None)

    p.add_argument("--save", default=None, help="Save PNG/PDF (static mode only)")
    p.add_argument("--dpi", type=int, default=200)
    p.add_argument("--title", default="CSI Heatmap")

    args = p.parse_args()
    for name in ("variance_window", "turbulence_window", "packet_variance_window"):
        if getattr(args, name) < 1:
            raise SystemExit(
                f"--{name.replace('_', '-')} must be at least 1 packet "
                f"(got {getattr(args, name)})."
            )
    return args


# ═══════════════════════════════════════════════════════════════════════════
# Input sources — each returns an iterator
#   CSV  yields list[str]
#   live yields str
# ═══════════════════════════════════════════════════════════════════════════


def open_csv_source(path: str) -> Iterator[list[str]]:
    fh = open(path, newline="")
    try:
        yield from csv.reader(fh)
    finally:
        fh.close()


def open_stdin_source() -> Iterator[str]:
    while True:
        line = sys.stdin.readline()
        if not line:
            return
        yield line.rstrip("\n\r")


def open_serial_source(port: str, baud: int, timeout: float) -> Iterator[str]:
    if pyserial is None:
        raise RuntimeError("pyserial is not installed (pip install pyserial)")
    ser = pyserial.Serial(port, baudrate=baud, timeout=timeout)
    try:
        while True:
            raw = ser.readline()
            if raw:
                yield raw.decode("utf-8", errors="replace").strip()
    finally:
        ser.close()


def input_paths(args) -> list[str]:
    """All positional paths plus the --csv alias, in order."""
    paths = list(args.input or [])
    if args.csv:
        paths.append(args.csv)
    return paths


def parse_subcarrier_list(spec: str) -> list[int]:
    """Parse '4,8,13' (or '4:8:13') into [4, 8, 13]."""
    return [int(x) for x in spec.replace(":", ",").split(",") if x.strip()]


def open_input_source(args) -> tuple[Iterator, bool]:
    """Returns (iterator, is_csv)."""
    if args.stdin:
        return open_stdin_source(), False
    paths = input_paths(args)
    if not paths:
        raise SystemExit("No input given. Pass a .csv path, a serial port, or --stdin.")
    path = paths[0]
    if path.lower().endswith(".csv") and not args.live:
        return open_csv_source(path), True
    if path.lower().endswith(".csv") and args.live:
        # replay CSV through the live pipeline
        return open_csv_source(path), True
    return open_serial_source(path, args.baud, args.serial_timeout), False


# ═══════════════════════════════════════════════════════════════════════════
# CSI blob → numbers (pure parsing, no math on amplitudes/phases)
# ═══════════════════════════════════════════════════════════════════════════


def extract_blob_from_line(line: str, column: int) -> str | None:
    parts = line.split(",")
    return parts[column].strip() if 0 <= column < len(parts) else None


def extract_blob_from_row(row: list[str], column: int) -> str | None:
    return row[column].strip() if 0 <= column < len(row) else None


def tokenize_blob(blob: str, strip_brackets: bool) -> list[float]:
    if strip_brackets:
        blob = blob.replace("[", "").replace("]", "")
    out: list[float] = []
    for tok in blob.split():
        try:
            out.append(float(tok))
        except ValueError:
            continue
    return out


def split_into_real_imaginary(
    values: list[float],
) -> tuple[list[float], list[float]] | None:
    """ESP32 CSI order is imag,real,imag,real,... Return (real, imag)."""
    if len(values) < 2:
        return None
    imag = values[0::2]
    real = values[1::2]
    n = min(len(real), len(imag))
    return real[:n], imag[:n]


# ═══════════════════════════════════════════════════════════════════════════
# DSP — separate functions for amplitude and phase
# ═══════════════════════════════════════════════════════════════════════════


def compute_amplitudes(real: list[float], imag: list[float]) -> list[float]:
    n = min(len(real), len(imag))
    return [math.hypot(real[j], imag[j]) for j in range(n)]


def compute_phases(real: list[float], imag: list[float]) -> list[float]:
    n = min(len(real), len(imag))
    return [math.atan2(imag[j], real[j]) for j in range(n)]


def decode_csi_blob(
    blob: str, strip_brackets: bool
) -> tuple[list[float], list[float]] | None:
    values = tokenize_blob(blob, strip_brackets)
    pair = split_into_real_imaginary(values)
    if pair is None:
        return None
    real, imag = pair
    return compute_amplitudes(real, imag), compute_phases(real, imag)


def decode_live_line(
    line: str, column: int, strip_brackets: bool
) -> tuple[list, list] | None:
    if "CSI_DATA" not in line:
        return None
    blob = extract_blob_from_line(line, column)
    if blob is None:
        return None
    return decode_csi_blob(blob, strip_brackets)


def decode_csv_row(
    row: list[str], column: int, strip_brackets: bool
) -> tuple[list, list] | None:
    blob = extract_blob_from_row(row, column)
    if blob is None:
        return None
    return decode_csi_blob(blob, strip_brackets)


# ═══════════════════════════════════════════════════════════════════════════
# Rolling variance and turbulence (per subcarrier)
# ═══════════════════════════════════════════════════════════════════════════


def compute_rolling_variance(matrix: np.ndarray, window: int) -> np.ndarray:
    """
    matrix: shape (K, T). Returns (K, T) where column t is the variance of
    the previous min(window, t+1) samples along the time axis.
    """
    K, T = matrix.shape
    out = np.zeros((K, T), dtype=np.float64)
    cs = np.cumsum(matrix, axis=1)
    cs2 = np.cumsum(matrix**2, axis=1)
    for t in range(T):
        w = min(window, t + 1)
        start = t - w
        if start < 0:
            s = cs[:, t]
            s2 = cs2[:, t]
        else:
            s = cs[:, t] - cs[:, start]
            s2 = cs2[:, t] - cs2[:, start]
        mean = s / w
        out[:, t] = np.maximum(s2 / w - mean**2, 0.0)
    return out


def compute_rolling_turbulence(matrix: np.ndarray, window: int) -> np.ndarray:
    """
    matrix: shape (K, T). Returns (K, T) where column t is the rolling
    coefficient of variation std(amplitudes) / mean(amplitudes) over the
    previous min(window, t+1) samples along the time axis. The mean is
    floored at an epsilon to avoid division by zero.
    """
    K, T = matrix.shape
    out = np.zeros((K, T), dtype=np.float64)
    cs = np.cumsum(matrix, axis=1)
    cs2 = np.cumsum(matrix**2, axis=1)
    for t in range(T):
        w = min(window, t + 1)
        start = t - w
        if start < 0:
            s = cs[:, t]
            s2 = cs2[:, t]
        else:
            s = cs[:, t] - cs[:, start]
            s2 = cs2[:, t] - cs2[:, start]
        mean = s / w
        var = np.maximum(s2 / w - mean**2, 0.0)
        out[:, t] = np.sqrt(var) / np.maximum(mean, 1e-9)
    return out


def compute_packet_turbulence(
    matrix: np.ndarray, subcarriers: list[int]
) -> np.ndarray:
    """
    matrix: shape (K, T). Computes one turbulence value per packet as
    std/mean of amplitude across the listed subcarrier rows (out-of-range
    indices are ignored). Returns a (1, T) strip.
    """
    idx = [i for i in subcarriers if 0 <= i < matrix.shape[0]]
    if len(idx) < 2:
        return np.zeros((1, matrix.shape[1]), dtype=np.float64)
    sel = matrix[idx, :]
    mean = sel.mean(axis=0)
    std = sel.std(axis=0)
    return (std / np.maximum(mean, 1e-9))[np.newaxis, :]


def compute_packet_turbulence_variance(
    matrix: np.ndarray, subcarriers: list[int], window: int
) -> np.ndarray:
    """
    matrix: shape (K, T).  Reduces every packet to a single turbulence value
    (see compute_packet_turbulence) and then takes the rolling variance of that
    one-packet-per-column series over the previous min(window, t+1) packets.
    Returns a (1, T) strip, i.e. one row for the whole time window.
    """
    return compute_rolling_variance(
        compute_packet_turbulence(matrix, subcarriers), window
    )


# ═══════════════════════════════════════════════════════════════════════════
# Sliding time-window buffer
# ═══════════════════════════════════════════════════════════════════════════


class CsiBuffer:
    """
    Holds the packets currently in view.  Everything the renderer asks for
    (amplitude, phase, rolling variance, turbulence, packet-turbulence and its
    rolling variance) is read out of here, so the optional Hampel filter is
    applied in push() — the one place packets enter — and every analysis
    downstream sees cleaned data.
    """

    def __init__(
        self,
        time_window: float,
        hampel: dict | None = None,
    ):
        self.time_window = time_window
        self.hampel = hampel or {}
        self.amps: collections.deque = collections.deque()
        self.phs: collections.deque = collections.deque()
        self.ts: collections.deque = collections.deque()
        self.K: int | None = None

    def push(self, amps, phs, ts) -> bool:
        if self.K is None:
            self.K = len(amps)
        elif len(amps) != self.K or len(phs) != self.K:
            return False
        if "amplitude" in self.hampel:
            amps = self.hampel["amplitude"].filter(amps)
        if "phase" in self.hampel:
            phs = self.hampel["phase"].filter(phs)
        self.amps.append(np.asarray(amps, dtype=np.float64))
        self.phs.append(np.asarray(phs, dtype=np.float64))
        self.ts.append(float(ts))
        while self.ts and self.ts[0] < ts - self.time_window:
            self.amps.popleft()
            self.phs.popleft()
            self.ts.popleft()
        return True

    def is_ready(self) -> bool:
        return len(self.amps) >= 2

    def subcarrier_bounds(self, lo, hi) -> tuple[int, int]:
        if self.K is None:
            return 0, 0
        if lo is None:
            return 0, self.K - 1
        return max(0, min(lo, self.K - 1)), max(0, min(hi, self.K - 1))

    def matrix(
        self,
        kind: str,
        lo: int,
        hi: int,
        var_window: int = 0,
        turb_window: int = 0,
        pkt_subcarriers: list[int] | None = None,
        pkt_var_window: int = 0,
    ) -> np.ndarray:
        src = (
            self.phs
            if kind == "phase"
            else self.amps
        )
        m = np.column_stack(list(src))
        if kind == "packet-turbulence":
            return compute_packet_turbulence(m, pkt_subcarriers or [])
        if kind == "packet-turbulence-variance":
            return compute_packet_turbulence_variance(
                m, pkt_subcarriers or [], pkt_var_window
            )
        m = m[lo : hi + 1, :]
        if kind == "variance":
            m = compute_rolling_variance(m, var_window)
        elif kind == "turbulence":
            m = compute_rolling_turbulence(m, turb_window)
        return m

    def x_extent_live(self) -> tuple[float, float]:
        t = list(self.ts)
        return t[0] - t[-1], 0.0

    def x_extent_static(self) -> tuple[float, float]:
        t = list(self.ts)
        if len(t) < 2:
            return 0.0, 1.0
        return 0.0, t[-1] - t[0]


# ═══════════════════════════════════════════════════════════════════════════
# Rendering
# ═══════════════════════════════════════════════════════════════════════════

DISPLAY_CONFIG = {
    "amplitude": dict(
        cmap_attr="amplitude_colormap",
        vmin_attr="vmin_amp",
        vmax_attr="vmax_amp",
        label="Amplitude",
        title="Amplitude",
    ),
    "phase": dict(
        cmap_attr="phase_colormap",
        vmin_attr="vmin_phase",
        vmax_attr="vmax_phase",
        label="Phase (rad)",
        title="Phase",
    ),
    "variance": dict(
        cmap_attr="variance_colormap",
        vmin_attr="vmin_var",
        vmax_attr="vmax_var",
        label="Variance of amplitude",
        title="Amplitude variance, rolling",
        window_attr="variance_window",
    ),
    "turbulence": dict(
        cmap_attr="turbulence_colormap",
        vmin_attr="vmin_turb",
        vmax_attr="vmax_turb",
        label="Std / mean of amplitude",
        title="Turbulence (σ/μ), rolling",
        window_attr="turbulence_window",
    ),
    "packet-turbulence": dict(
        cmap_attr="packet_turbulence_colormap",
        vmin_attr="vmin_pkt",
        vmax_attr="vmax_pkt",
        label="Std / mean across selected subcarriers",
        title="Per-packet turbulence (σ/μ over fixed subcarriers)",
        ylabel="Packet (1 row)",
    ),
    "packet-turbulence-variance": dict(
        cmap_attr="packet_variance_colormap",
        vmin_attr="vmin_pktvar",
        vmax_attr="vmax_pktvar",
        label="Variance of per-packet turbulence",
        title="Per-packet turbulence variance, rolling",
        ylabel="Packet (1 row)",
        window_attr="packet_variance_window",
    ),
}

# Modes that collapse every subcarrier into a single row, so their y-axis is a
# packet index 0..1 rather than the subcarrier range.
SINGLE_ROW_MODES = ("packet-turbulence", "packet-turbulence-variance")


def panel_title(mode: str, args) -> str:
    """Panel title, naming the packet window for the rolling modes."""
    cfg = DISPLAY_CONFIG[mode]
    title = cfg["title"]
    window_attr = cfg.get("window_attr")
    if window_attr:
        title = f"{title} ({getattr(args, window_attr)} pkts)"
    return title


def build_figure(display_modes):
    n = len(display_modes)
    fig, axes = plt.subplots(n, 1, figsize=(12, 4.5 * n), sharex=True)
    if n == 1:
        axes = [axes]
    return fig, axes


def draw_or_update(image, ax, matrix, extent, mode, args, fig):
    cfg = DISPLAY_CONFIG[mode]
    if image is None:
        image = ax.imshow(
            matrix,
            origin="lower",
            aspect="auto",
            extent=extent,
            cmap=getattr(args, cfg["cmap_attr"]),
            vmin=getattr(args, cfg["vmin_attr"]),
            vmax=getattr(args, cfg["vmax_attr"]),
        )
        ax.set_ylabel(cfg.get("ylabel", "Subcarrier index"))
        ax.set_title(panel_title(mode, args))
        cbar = fig.colorbar(image, ax=ax, pad=0.02)
        cbar.set_label(cfg["label"])
        return image, cbar
    image.set_data(matrix)
    image.set_extent(extent)
    return image, None


def finalise_axes(ax, y_lo, y_hi, first_axis, x_lo, x_hi):
    ax.set_xlim(x_lo, x_hi)
    ax.set_ylim(y_lo, y_hi + 1)
    if first_axis:
        ax.set_xlabel("Time (s, 0 = now)")


# ═══════════════════════════════════════════════════════════════════════════
# Live loop
# ═══════════════════════════════════════════════════════════════════════════


def run_live(args):
    plt.ion()  # interactive, only for live
    source, is_csv = open_input_source(args)
    paths = input_paths(args)
    src = paths[0] if paths else ""
    name_part = f"{Path(src).name} — " if is_csv and src else ""
    strip_brackets = is_csv or args.no_brackets
    hampel = build_hampel_filters(args)
    hampel_part = f"{hampel_label(hampel)}, " if hampel else ""
    buf = CsiBuffer(args.time_window, hampel)

    sc_lo, sc_hi = (None, None)
    if args.subcarrier_range:
        sc_lo, sc_hi = (int(x) for x in args.subcarrier_range.split(":"))

    fig, axes = build_figure(args.display)
    images = {m: None for m in args.display}

    pkt_sc = parse_subcarrier_list(args.packet_subcarriers)

    total = 0
    render_period = max(1, int(round(1.0 / args.render_rate)))

    try:
        for row in source:
            if isinstance(row, str):
                decoded = decode_live_line(row, args.csi_column, strip_brackets)
                ts = time.time()
            else:
                decoded = decode_csv_row(row, args.csi_column, strip_brackets)
                try:
                    ts = float(row[args.timestamp_column])
                except (ValueError, IndexError):
                    ts = time.time()

            if decoded is None:
                continue
            amps, phs = decoded
            if not buf.push(amps, phs, ts):
                continue
            total += 1

            if not buf.is_ready() or total % render_period:
                continue

            y_lo, y_hi = buf.subcarrier_bounds(sc_lo, sc_hi)
            x_lo, x_hi = buf.x_extent_live()

            for idx, mode in enumerate(args.display):
                m = buf.matrix(
                    mode,
                    y_lo,
                    y_hi,
                    var_window=args.variance_window,
                    turb_window=args.turbulence_window,
                    pkt_subcarriers=pkt_sc,
                    pkt_var_window=args.packet_variance_window,
                )
                if mode in SINGLE_ROW_MODES:
                    y_lo_p, y_hi_p = 0, 1
                else:
                    y_lo_p, y_hi_p = y_lo, y_hi + 1
                image, _ = draw_or_update(
                    images[mode],
                    axes[idx],
                    m,
                    (x_lo, x_hi, y_lo_p, y_hi_p),
                    mode,
                    args,
                    fig,
                )
                images[mode] = image
                finalise_axes(
                    axes[idx],
                    y_lo_p,
                    y_hi_p - 1,
                    first_axis=(idx == len(args.display) - 1),
                    x_lo=-args.time_window,
                    x_hi=0.0,
                )

            fig.suptitle(
                f"{args.title} — {name_part}last {args.time_window:.0f} s, "
                f"sc {y_lo}–{y_hi}, {hampel_part}total={total}"
            )
            fig.canvas.flush_events()
            plt.pause(0.01)

    except KeyboardInterrupt:
        print("\nStopped.", file=sys.stderr)
    finally:
        print(f"Total packets: {total}", file=sys.stderr)
        for channel, flt in hampel.items():
            print(f"Hampel ({channel}): {flt.summary()}", file=sys.stderr)


# ═══════════════════════════════════════════════════════════════════════════
# Static (CSV) loop
# ═══════════════════════════════════════════════════════════════════════════


def load_csv_file(path: str, args, hampel: dict | None = None) -> tuple[CsiBuffer, int]:
    """Decode one CSV into a buffer. Returns (buffer, packet_count)."""
    buf = CsiBuffer(time_window=float("inf"), hampel=hampel)
    total = 0
    for row in open_csv_source(path):
        decoded = decode_csv_row(row, args.csi_column, True)
        if decoded is None:
            continue
        try:
            ts = float(row[args.timestamp_column])
        except (ValueError, IndexError):
            ts = float(total)
        if buf.push(*decoded, ts):
            total += 1
        if args.max_packets and total >= args.max_packets:
            break
    return buf, total


def run_static(args):
    sc_lo, sc_hi = (None, None)
    if args.subcarrier_range:
        sc_lo, sc_hi = (int(x) for x in args.subcarrier_range.split(":"))

    paths = input_paths(args)
    if not paths:
        raise SystemExit("No input given. Pass a .csv path, a serial port, or --stdin.")

    entries: list[tuple[str, CsiBuffer, int]] = []
    pkt_sc = parse_subcarrier_list(args.packet_subcarriers)
    # Validate the flags once, then give every file its own filter state so one
    # run's window median never leaks into the next file.
    hampel_spec = build_hampel_filters(args)
    for path in paths:
        hampel = build_hampel_filters(args)
        try:
            buf, total = load_csv_file(path, args, hampel)
        except OSError as exc:
            print(f"Warning: could not read {path}: {exc}", file=sys.stderr)
            continue
        if total == 0:
            print(f"Warning: no CSI rows parsed from {path}, skipping", file=sys.stderr)
            continue
        detail = ""
        if hampel:
            replaced = ", ".join(
                f"{channel} {flt.replaced}/{flt.samples}"
                for channel, flt in hampel.items()
            )
            detail = f", Hampel replaced {replaced}"
        print(f"Loaded {total} packets from {Path(path).name}{detail}", file=sys.stderr)
        entries.append((path, buf, total))

    if not entries:
        raise SystemExit(
            "No CSI rows parsed. Check --csi-column (expected 0-based index of "
            "the bracketed blob) and whether your CSV uses brackets."
        )

    modes = args.display
    n_rows, n_cols = len(entries), len(modes)
    figsize = (12, 4.5 * n_cols) if n_rows == 1 else (max(12, 7 * n_cols), 4.5 * n_rows)
    fig, grid = plt.subplots(n_rows, n_cols, squeeze=False, figsize=figsize)

    for r, (path, buf, total) in enumerate(entries):
        y_lo, y_hi = buf.subcarrier_bounds(sc_lo, sc_hi)
        x_lo, x_hi = buf.x_extent_static()
        t = list(buf.ts)
        for c, mode in enumerate(modes):
            ax = grid[r][c]
            m = buf.matrix(
                mode,
                y_lo,
                y_hi,
                var_window=args.variance_window,
                turb_window=args.turbulence_window,
                pkt_subcarriers=pkt_sc,
                pkt_var_window=args.packet_variance_window,
            )
            if mode in SINGLE_ROW_MODES:
                y_lo_p, y_hi_p = 0, 1
            else:
                y_lo_p, y_hi_p = y_lo, y_hi + 1
            draw_or_update(None, ax, m, (x_lo, x_hi, y_lo_p, y_hi_p), mode, args, fig)
            ax.set_xlim(x_lo, x_hi)
            ax.set_ylim(y_lo_p, y_hi_p)
            if n_rows > 1:
                ax.set_title(f"{panel_title(mode, args)} — {Path(path).name} ({total} pkts)")
            if r == n_rows - 1:
                ax.set_xlabel("Time since start (s)" if t[-1] > 1e9 else "Packet index")

    hampel_part = f", {hampel_label(hampel_spec)}" if hampel_spec else ""
    if n_rows > 1:
        fig.suptitle(f"{args.title} — {n_rows} files{hampel_part}")
    else:
        src_name = Path(entries[0][0]).name
        name_part = f"  —  {src_name}" if src_name else ""
        _, buf, total = entries[0]
        y_lo, y_hi = buf.subcarrier_bounds(sc_lo, sc_hi)
        fig.suptitle(
            f"{args.title}{name_part}  —  sc {y_lo}–{y_hi}, "
            f"{total} packets{hampel_part}"
        )

    fig.tight_layout()

    if args.save:
        fig.savefig(args.save, dpi=args.dpi)
        print(f"Saved {args.save}", file=sys.stderr)
    else:
        plt.show(block=True)


# ═══════════════════════════════════════════════════════════════════════════
# Main
# ═══════════════════════════════════════════════════════════════════════════


def main():
    args = parse_args()
    paths = input_paths(args)
    if args.stdin:
        run_live(args)
        return
    if len(paths) > 1:
        if args.live:
            raise SystemExit("--live is not supported with multiple input files.")
        if not all(p.lower().endswith(".csv") for p in paths):
            raise SystemExit("Multiple inputs are only supported for .csv files.")
        run_static(args)
        return
    path = paths[0] if paths else None
    if args.live or (path and not path.lower().endswith(".csv")):
        run_live(args)
    else:
        run_static(args)


if __name__ == "__main__":
    main()
