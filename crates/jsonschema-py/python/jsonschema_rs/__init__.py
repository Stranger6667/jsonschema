from __future__ import annotations

from functools import cache
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from typing import Any

try:
    from .jsonschema_rs import (
        Draft4,
        Draft4Validator,
        Draft6,
        Draft6Validator,
        Draft7,
        Draft7Validator,
        Draft201909,
        Draft201909Validator,
        Draft202012,
        Draft202012Validator,
        CanonicalSchema,
        EmailOptions,
        Evaluation,
        FancyRegexOptions,
        HttpOptions,
        JsonTextValidator,
        NumberFormat,
        RegexOptions,
        Registry,
        Resolver,
        Resolved,
        ValidationErrorKind,
        Validator,
        ValidatorMap,
        canonicalize,
        dereference,
        evaluate,
        is_valid,
        iter_errors,
        known_formats,
        meta,
        number_format,
        validate,
        validator_at,
        validator_cls_for,
        validator_map_for,
        bundle,
        validator_for,
    )
except ModuleNotFoundError as exc:
    import sys
    import sysconfig

    # Extension absent (not a load/symbol error, which raises ImportError): older pip
    # installs the GIL-only abi3 wheel on free-threaded Python, whose .so is not a
    # valid extension there, so it is present on disk yet unimportable.
    if exc.name == f"{__name__}.jsonschema_rs" and sysconfig.get_config_var("Py_GIL_DISABLED"):
        version = f"{sys.version_info.major}.{sys.version_info.minor}t"
        raise ModuleNotFoundError(
            f"jsonschema-rs has no free-threaded wheel for Python {version}; the "
            f"installed abi3 wheel cannot load. Use a Python build with a free-threaded "
            f"wheel, or build from source."
        ) from exc
    raise

from . import canonical


@cache
def _json_path_escapes() -> dict[int, str]:
    escapes = {code: f"\\u{code:04x}" for code in range(32)}
    escapes.update(str.maketrans({"'": r"\'", "\\": r"\\"}))
    return escapes


class ValidationError(ValueError):
    """An instance is invalid under a provided schema."""

    __slots__ = (
        "absolute_keyword_location",
        "evaluation_path",
        "instance",
        "instance_path",
        "kind",
        "message",
        "schema_path",
        "verbose_message",
    )

    message: str
    verbose_message: str
    schema_path: list[str | int]
    instance_path: list[str | int]
    evaluation_path: list[str | int]
    kind: ValidationErrorKind
    instance: Any
    absolute_keyword_location: str | None

    def __init__(
        self,
        message: str,
        verbose_message: str,
        schema_path: list[str | int],
        instance_path: list[str | int],
        evaluation_path: list[str | int],
        kind: ValidationErrorKind,
        instance: Any,
        absolute_keyword_location: str | None = None,
    ) -> None:
        ValueError.__init__(self, verbose_message)
        self.message = message
        self.verbose_message = verbose_message
        self.schema_path = schema_path
        self.instance_path = instance_path
        self.evaluation_path = evaluation_path
        self.kind = kind
        self.instance = instance
        self.absolute_keyword_location = absolute_keyword_location

    @property
    def json_path(self) -> str:
        """Return the location of the invalid value as a JSONPath expression."""
        parts = ["$"]
        for segment in self.instance_path:
            if isinstance(segment, int):
                parts.append(f"[{segment}]")
            elif segment.isascii() and segment.isidentifier() and not segment.startswith("_"):
                parts.append(f".{segment}")
            else:
                parts.append(f"['{segment.translate(_json_path_escapes())}']")
        return "".join(parts)

    def __str__(self) -> str:
        return self.verbose_message

    def __repr__(self) -> str:
        return f"<ValidationError: '{self.message}'>"

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, ValidationError):
            return NotImplemented
        return (
            self.message == other.message
            and self.schema_path == other.schema_path
            and self.instance_path == other.instance_path
        )

    def __hash__(self) -> int:
        return hash((self.message, tuple(self.schema_path), tuple(self.instance_path)))


class ReferencingError(Exception):
    """A reference could not be resolved or its resource could not be retrieved."""

    message: str

    def __init__(self, message: str) -> None:
        super().__init__(message)
        self.message = message

    def __str__(self) -> str:
        return self.message

    def __repr__(self) -> str:
        return f"<ReferencingError: '{self.message}'>"

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, ReferencingError):
            return NotImplemented
        return self.message == other.message

    def __hash__(self) -> int:
        return hash(self.message)


__all__ = [
    "ReferencingError",
    "ValidationError",
    "CanonicalSchema",
    "canonical",
    "canonicalize",
    "ValidationErrorKind",
    "Evaluation",
    "bundle",
    "dereference",
    "is_valid",
    "validate",
    "iter_errors",
    "evaluate",
    "validator_at",
    "validator_cls_for",
    "validator_for",
    "validator_map_for",
    "ValidatorMap",
    "number_format",
    "known_formats",
    "NumberFormat",
    "Draft4",
    "Draft6",
    "Draft7",
    "Draft201909",
    "Draft202012",
    "Draft4Validator",
    "Draft6Validator",
    "Draft7Validator",
    "Draft201909Validator",
    "Draft202012Validator",
    "Validator",
    "JsonTextValidator",
    "Registry",
    "Resolver",
    "Resolved",
    "EmailOptions",
    "FancyRegexOptions",
    "HttpOptions",
    "RegexOptions",
    "meta",
]

del TYPE_CHECKING, annotations  # noqa: F821
