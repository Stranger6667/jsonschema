from __future__ import annotations

import sys

from ..jsonschema_rs import canonical as _canonical

Containment = _canonical.Containment
UnknownContainmentReason = _canonical.UnknownContainmentReason
UnknownSatisfiabilityReason = _canonical.UnknownSatisfiabilityReason
Satisfiability = _canonical.Satisfiability
Distinctness = _canonical.Distinctness
RawReason = _canonical.RawReason
CanonicalKind = _canonical.CanonicalKind
TrueView = _canonical.TrueView
FalseView = _canonical.FalseView
MultiTypeView = _canonical.MultiTypeView
TypedGroupView = _canonical.TypedGroupView
StringView = _canonical.StringView
NumberView = _canonical.NumberView
IntegerView = _canonical.IntegerView
ArrayView = _canonical.ArrayView
ContainsView = _canonical.ContainsView
EncodedContentView = _canonical.EncodedContentView
ObjectView = _canonical.ObjectView
NameFailsView = _canonical.NameFailsView
UndeclaredValueFailsView = _canonical.UndeclaredValueFailsView
PatternValueFailsView = _canonical.PatternValueFailsView
NotView = _canonical.NotView
AllOfView = _canonical.AllOfView
AnyOfView = _canonical.AnyOfView
OneOfView = _canonical.OneOfView
ReferenceView = _canonical.ReferenceView
ConstView = _canonical.ConstView
EnumView = _canonical.EnumView
RawView = _canonical.RawView
AlwaysValid = _canonical.AlwaysValid
Cause = _canonical.Cause
UnsatisfiableReason = _canonical.UnsatisfiableReason
find_always_valid = _canonical.find_always_valid
find_unsatisfiable = _canonical.find_unsatisfiable
find_unsatisfiable_branches = _canonical.find_unsatisfiable_branches

CanonicalViewType = (
    TrueView
    | FalseView
    | MultiTypeView
    | TypedGroupView
    | StringView
    | NumberView
    | IntegerView
    | ArrayView
    | ObjectView
    | NotView
    | AllOfView
    | AnyOfView
    | OneOfView
    | ReferenceView
    | ConstView
    | EnumView
    | RawView
)

json = _canonical.json
schema = _canonical.schema
# Native submodules are attributes only; registering them makes `import jsonschema_rs.canonical.json` work.
sys.modules[f"{__name__}.json"] = json
sys.modules[f"{__name__}.schema"] = schema


class CanonicalizationError(ValueError):
    """A schema could not be reduced to canonical form."""

    message: str

    def __init__(self, message: str) -> None:
        super().__init__(message)
        self.message = message

    def __str__(self) -> str:
        return self.message


class InvalidSchemaType(CanonicalizationError):
    """The schema root is neither a boolean nor an object."""


class InvalidPattern(CanonicalizationError):
    """A ``pattern`` value is not a valid regular expression."""


class IncompatibleOperands(CanonicalizationError):
    """Operands of a set operation cannot be combined."""


class UnsupportedOperand(CanonicalizationError):
    """A set operation reached an operand the canonical form does not support."""


class UnsupportedResult(CanonicalizationError):
    """A set operation ran, and the canonical form does not support its result."""


__all__ = [
    "AllOfView",
    "AlwaysValid",
    "AnyOfView",
    "ArrayView",
    "CanonicalViewType",
    "CanonicalKind",
    "CanonicalizationError",
    "Cause",
    "Containment",
    "ConstView",
    "ContainsView",
    "Distinctness",
    "EncodedContentView",
    "EnumView",
    "FalseView",
    "IncompatibleOperands",
    "IntegerView",
    "InvalidPattern",
    "InvalidSchemaType",
    "MultiTypeView",
    "NameFailsView",
    "NotView",
    "ObjectView",
    "OneOfView",
    "RawReason",
    "RawView",
    "ReferenceView",
    "Satisfiability",
    "StringView",
    "NumberView",
    "PatternValueFailsView",
    "TrueView",
    "TypedGroupView",
    "UndeclaredValueFailsView",
    "UnknownContainmentReason",
    "UnknownSatisfiabilityReason",
    "UnsatisfiableReason",
    "UnsupportedOperand",
    "UnsupportedResult",
    "find_always_valid",
    "find_unsatisfiable",
    "find_unsatisfiable_branches",
    "json",
    "schema",
]
