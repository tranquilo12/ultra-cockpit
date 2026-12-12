"""Canonical Python mirror of the two-axis taint lattice for 3-way Rust == Python == SQLite parity."""

from __future__ import annotations

from dataclasses import dataclass
from enum import IntEnum, IntFlag


class DataTier(IntEnum):
    T2_PUBLIC = 1
    T1_WORKSPACE = 2
    T0_SOVEREIGN = 3


class Provenance(IntFlag):
    NONE = 0
    INKLING = 1 << 0
    GOOGLE_AI = 1 << 1
    GEMMA = 1 << 2
    D9 = 1 << 3
    AUP_SENSITIVE_EVAL = 1 << 4


VALID_PROVENANCE_MASK = 0b0001_1111


@dataclass(frozen=True)
class TaintLabel:
    tier: DataTier
    provenance: Provenance

    def is_valid(self) -> bool:
        if int(self.tier) not in (1, 2, 3):
            return False
        if int(self.provenance) < 0 or int(self.provenance) > VALID_PROVENANCE_MASK:
            return False
        if (self.provenance & Provenance.D9) and self.tier != DataTier.T0_SOVEREIGN:
            return False
        return True

    def dominates(self, parent: TaintLabel) -> bool:
        return self.tier >= parent.tier and (
            (int(self.provenance) & int(parent.provenance)) == int(parent.provenance)
        )


def validate_transition(src: TaintLabel, dst: TaintLabel) -> bool:
    return src.is_valid() and dst.is_valid() and dst.dominates(src)


def all_raw_states() -> list[TaintLabel]:
    return [
        TaintLabel(tier=tier, provenance=Provenance(bits))
        for tier in (DataTier.T2_PUBLIC, DataTier.T1_WORKSPACE, DataTier.T0_SOVEREIGN)
        for bits in range(VALID_PROVENANCE_MASK + 1)
    ]
