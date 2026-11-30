#!/usr/bin/env python3
"""
filters.py — Optional pre-analysis filters shared by the CSI scripts.

The Hampel filter is the outlier detector used here: for every packet it keeps a
trailing window of the last `window` samples, works out the window median and the
median absolute deviation (MAD), and swaps the current sample for the median when
it sits further than `threshold` standard deviations away.  The MAD is converted
into a standard-deviation estimate with the Gaussian consistency factor (1.4826),
so `--hampel-threshold 5.0` means "5 sigma".

It is applied at ingest — before amplitude/phase are ever plotted and before
rolling variance, turbulence or packet-turbulence are computed — so every derived
panel sees the same cleaned series.

Two details matter at the short window these scripts default to (7 packets):

  * No feedback.  The window always holds the *measured* packets, never values
    this filter has already replaced.  Feeding replacements back in collapses the
    MAD towards zero and the filter then flags everything behind it.

  * Scale floor.  A MAD taken from 7 samples is a very noisy estimate of sigma
    (its 5th percentile is about 0.3 sigma), so a plain 7-packet Hampel rejects
    roughly 1% of pure Gaussian noise even at "5 sigma".  The local estimate is
    therefore floored with a robust sigma measured over a much longer trailing
    window (--hampel-scale-window, default 8x the median window).  That is what
    makes the threshold mean real standard deviations: it removes impulses while
    leaving genuine signal swings — motion, level shifts, drift — alone.  Set
    --hampel-scale-window equal to --hampel-window for the textbook filter and
    its much touchier behaviour.

  * Small-sample MAD bias.  1.4826 * MAD is only unbiased for long windows, so
    the estimate is divided by the measured bias for the window in use
    (0.877 at 7 packets, 0.985 at 51).  See MAD_BIAS_N / MAD_BIAS_C.

The filter is *causal*: the window trails the current packet instead of being
centred on it.  That costs a little symmetry but means live (streaming) and CSV
replay produce identical output.

Examples:
    python csi_heatmap.py motion.csv --hampel
    python csi_heatmap.py motion.csv --hampel --hampel-window 15 --hampel-threshold 3.0
    python csi_heatmap.py motion.csv --hampel --hampel-channel both
    python csi_heatmap.py motion.csv --hampel --hampel-scale-window 7   # classic
    python plot_csi.py --csv still.csv --hampel
"""

from __future__ import annotations

import numpy as np

# 1 / Phi^-1(0.75): scales MAD into a sigma estimate for Gaussian data.
MAD_TO_SIGMA = 1.482602

DEFAULT_HAMPEL_WINDOW = 7
DEFAULT_HAMPEL_THRESHOLD = 5.0
# Floor window for the noise scale, as a multiple of --hampel-window.
DEFAULT_HAMPEL_SCALE_FACTOR = 8

# E[1.4826 * MAD] / sigma for a centred window of n Gaussian samples, measured by
# Monte Carlo (150k windows).  Below ~100 samples the MAD around a sample median
# sits low, so the raw sigma estimate has to be divided by these to stay honest.
MAD_BIAS_N = np.array(
    [3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 25, 31, 41, 51, 61, 71, 81, 91, 101, 121, 151, 201]
)
MAD_BIAS_C = np.array(
    [
        0.6749, 0.8213, 0.8773, 0.9072, 0.9265, 0.9374, 0.9451, 0.9540, 0.9573,
        0.9633, 0.9675, 0.9747, 0.9816, 0.9850, 0.9880, 0.9895, 0.9903, 0.9916,
        0.9925, 0.9933, 0.9947, 0.9965,
    ]
)


def mad_bias_factor(n: int) -> float:
    """Measured downward bias of 1.4826·MAD for a window of n samples."""
    return float(np.interp(n, MAD_BIAS_N, MAD_BIAS_C))


class HampelFilter:
    """
    Streaming Hampel filter, one independent filter per column (subcarrier).

    filter(values) returns a cleaned copy of `values` and counts what it
    replaced.  scale_window floors the noise-scale estimate (see the module
    docstring); scale_window <= window disables the floor.

    circular=True treats the values as angles: deviations are wrapped into
    (-pi, pi] before being compared, which stops ordinary +/-pi phase wraps from
    looking like outliers.
    """

    def __init__(
        self,
        window: int = DEFAULT_HAMPEL_WINDOW,
        threshold: float = DEFAULT_HAMPEL_THRESHOLD,
        scale_window: int | None = None,
        circular: bool = False,
        eps: float = 1e-12,
    ):
        window = int(window)
        if window < 3:
            raise ValueError("Hampel window must be at least 3 packets")
        if threshold <= 0:
            raise ValueError("Hampel threshold must be positive")
        scale_window = (
            DEFAULT_HAMPEL_SCALE_FACTOR * window
            if scale_window is None
            else int(scale_window)
        )
        if scale_window < 0:
            raise ValueError("Hampel scale window must not be negative")
        self.window = window
        self.threshold = float(threshold)
        self.scale_window = max(scale_window, window)
        self.circular = bool(circular)
        self.eps = float(eps)
        self._bias_cache: dict[int, float] = {}
        self._reset_state()

    def _reset_state(self) -> None:
        self._values: np.ndarray | None = None  # (window, K) raw packets
        self._scales: np.ndarray | None = None  # (scale_window, K) raw packets
        self._pos = 0
        self._scale_pos = 0
        self._filled = 0
        self._scale_filled = 0
        self.replaced = 0
        self.samples = 0

    def _deviations(self, values: np.ndarray, centre: np.ndarray) -> np.ndarray:
        """Signed deviation from `centre`, wrapped into (-pi, pi] when circular."""
        if self.circular:
            return np.angle(np.exp(1j * (values - centre)))
        return values - centre

    def _sigma(self, samples: np.ndarray) -> np.ndarray:
        """Per-column sigma estimate from a window of raw packets."""
        n = samples.shape[0]
        centre = np.median(samples, axis=0)
        mad = np.median(np.abs(self._deviations(samples, centre)), axis=0)
        if n not in self._bias_cache:
            self._bias_cache[n] = mad_bias_factor(n)
        return MAD_TO_SIGMA * mad / self._bias_cache[n]

    def filter(self, values) -> np.ndarray:
        x = np.asarray(values, dtype=np.float64)
        k = x.shape[0]

        if self._values is None or self._values.shape[1] != k:
            self._values = np.zeros((self.window, k), dtype=np.float64)
            self._scales = np.zeros((self.scale_window, k), dtype=np.float64)
            self._pos = 0
            self._scale_pos = 0
            self._filled = 0
            self._scale_filled = 0

        # Trailing windows of raw packets, oldest first, current sample last.
        n = min(self._filled + 1, self.window)
        self._values[self._pos] = x
        local = self._values[(np.arange(self._pos - n + 1, self._pos + 1)) % self.window]

        m = min(self._scale_filled + 1, self.scale_window)
        self._scales[self._scale_pos] = x
        scale_win = self._scales[
            (np.arange(self._scale_pos - m + 1, self._scale_pos + 1)) % self.scale_window
        ]

        out = x
        if n >= 3:
            centre = np.median(local, axis=0)
            sigma = self._sigma(local)
            if self.scale_window > self.window and m >= 5:
                # Floor: a 7-packet MAD is too jumpy to trust on its own.
                sigma = np.maximum(sigma, self._sigma(scale_win))
            resid = np.abs(self._deviations(x, centre))
            # sigma == 0 means the window is flat (e.g. a null subcarrier):
            # there is no spread to judge against, so leave it alone.
            flagged = (sigma > self.eps) & (resid > self.threshold * sigma)
            if flagged.any():
                out = x.copy()
                out[flagged] = centre[flagged]
                self.replaced += int(flagged.sum())

        self.samples += k
        self._pos = (self._pos + 1) % self.window
        self._scale_pos = (self._scale_pos + 1) % self.scale_window
        self._filled = min(self._filled + 1, self.window)
        self._scale_filled = min(self._scale_filled + 1, self.scale_window)
        return out

    def reset(self) -> None:
        self._reset_state()

    def summary(self) -> str:
        pct = 100.0 * self.replaced / self.samples if self.samples else 0.0
        floor = (
            f", scale window {self.scale_window} pkts"
            if self.scale_window > self.window
            else ", scale floor off"
        )
        return (
            f"window {self.window} pkts, threshold {self.threshold:g} sigma"
            f"{floor} — {self.replaced}/{self.samples} samples replaced ({pct:.2f}%)"
        )


def add_hampel_arguments(parser, default_channel: str = "amplitude") -> None:
    """Registers the --hampel flags used by csi_heatmap.py and plot_csi.py."""
    group = parser.add_argument_group("outlier filtering")
    group.add_argument(
        "--hampel",
        action="store_true",
        help="Optional Hampel filter: replace outlier packets with their window "
        "median before anything else is computed (off by default)",
    )
    group.add_argument(
        "--hampel-window",
        type=int,
        default=DEFAULT_HAMPEL_WINDOW,
        metavar="N",
        help=f"Trailing window in packets for the Hampel filter (default "
        f"{DEFAULT_HAMPEL_WINDOW})",
    )
    group.add_argument(
        "--hampel-threshold",
        type=float,
        default=DEFAULT_HAMPEL_THRESHOLD,
        metavar="SIGMA",
        help="Hampel rejection threshold in standard deviations, MAD-scaled "
        f"(default {DEFAULT_HAMPEL_THRESHOLD:g})",
    )
    group.add_argument(
        "--hampel-scale-window",
        type=int,
        default=None,
        metavar="N",
        help="Trailing window in packets used to floor the noise-scale estimate, "
        f"which is what makes the threshold behave like real sigma at short "
        f"windows (default {DEFAULT_HAMPEL_SCALE_FACTOR}x --hampel-window). Set "
        "it equal to --hampel-window for the textbook filter",
    )
    group.add_argument(
        "--hampel-channel",
        choices=["amplitude", "phase", "both"],
        default=default_channel,
        help="Which CSI channel to filter (default %(default)s). 'phase' and "
        "'both' wrap the deviations, so ordinary +/-pi wraps are not flagged",
    )


def build_hampel_filters(args) -> dict[str, HampelFilter]:
    """
    Turns parsed args into {channel: HampelFilter}, or {} when --hampel is off.
    Exits with a clear message on nonsense window/threshold values.
    """
    if not getattr(args, "hampel", False):
        return {}
    try:
        common = dict(
            window=getattr(args, "hampel_window", DEFAULT_HAMPEL_WINDOW),
            threshold=getattr(args, "hampel_threshold", DEFAULT_HAMPEL_THRESHOLD),
            scale_window=getattr(args, "hampel_scale_window", None),
        )
        filters: dict[str, HampelFilter] = {}
        if getattr(args, "hampel_channel", "amplitude") in ("amplitude", "both"):
            filters["amplitude"] = HampelFilter(**common)
        if getattr(args, "hampel_channel", "amplitude") in ("phase", "both"):
            filters["phase"] = HampelFilter(circular=True, **common)
        return filters
    except ValueError as exc:
        raise SystemExit(f"{exc} (check --hampel-window / --hampel-threshold)")


def hampel_label(filters: dict[str, HampelFilter]) -> str:
    """Short 'hampel amp 7pkt/5σ' tag for plot titles, '' when disabled."""
    if not filters:
        return ""
    channels = "+".join(
        {"amplitude": "amp", "phase": "phase"}[ch]
        for ch in ("amplitude", "phase")
        if ch in filters
    )
    first = next(iter(filters.values()))
    return f"hampel {channels} {first.window}pkt/{first.threshold:g}σ"
