//! Audited Singularity byte-kernel registry and contract validation for Blazar `asm fn` (Wave E5A).
//!
//! All entries mirror `tools/singularity/kernels/bytes.sasm` (`singularity contract --json`)
//! and `tools/blazar/simd/src/specs.rs`. Emitted Blazar code stays `#![forbid(unsafe_code)]`
//! and dispatches through `::blazar_simd::singularity::*` gated by `kernel_supported(...)`
//! (`BARYON_BLAZAR_ASM=0` kill switch + target check), falling back to the safe Blazar body.

use crate::generics::GType;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SingularityKernelContract {
    pub(crate) id: &'static str,
    pub(crate) file: &'static str,
    pub(crate) name: &'static str,
    pub(crate) reads: &'static str,
    pub(crate) term: &'static str,
    pub(crate) dispatch_fn: &'static str,
    pub(crate) has_param: bool,
}

impl SingularityKernelContract {
    pub(crate) fn expected_params(&self) -> Vec<GType> {
        if self.has_param {
            vec![GType::Bytes, GType::U64]
        } else {
            vec![GType::Bytes]
        }
    }

    pub(crate) fn expected_ret(&self) -> GType {
        GType::U64
    }

    pub(crate) fn signature_display(&self) -> &'static str {
        if self.has_param {
            "fn(Bytes, u64) -> u64"
        } else {
            "fn(Bytes) -> u64"
        }
    }
}

pub(crate) const AUDITED_KERNELS: &[SingularityKernelContract] = &[
    SingularityKernelContract {
        id: "bytes.sasm::find_byte",
        file: "bytes.sasm",
        name: "find_byte",
        reads: "page",
        term: "first",
        dispatch_fn: "::blazar_simd::singularity::find_byte_u64",
        has_param: true,
    },
    SingularityKernelContract {
        id: "bytes.sasm::count_byte",
        file: "bytes.sasm",
        name: "count_byte",
        reads: "page",
        term: "tally",
        dispatch_fn: "::blazar_simd::singularity::count_byte_u64",
        has_param: true,
    },
    SingularityKernelContract {
        id: "bytes.sasm::find_json_escape",
        file: "bytes.sasm",
        name: "find_json_escape",
        reads: "page",
        term: "first",
        dispatch_fn: "::blazar_simd::singularity::find_json_escape_u64",
        has_param: false,
    },
];

/// Validate syntax & path safety of a `kernel "<file.sasm>::<name>"` specifier (`E-ASM-001`).
pub(crate) fn validate_kernel_spec_syntax(spec: &str) -> Result<(&str, &str), String> {
    if spec.is_empty() || spec.contains('\0') {
        return Err("kernel spec cannot be empty or contain NUL".into());
    }
    let Some((file, name)) = spec.split_once("::") else {
        return Err(format!(
            "invalid kernel spec `{spec}`; expected `\"<file>.sasm::<kernel_name>\"`"
        ));
    };
    if name.contains("::") || name.is_empty() {
        return Err(format!(
            "invalid kernel name in `{spec}`; expected `\"<file>.sasm::<kernel_name>\"`"
        ));
    }
    if file.is_empty()
        || !file.ends_with(".sasm")
        || file.starts_with('/')
        || file.contains('\\')
        || file.contains("..")
        || file.contains('/')
    {
        return Err(format!(
            "invalid kernel file `{file}` in `{spec}`; must be a bare `<name>.sasm` filename with no path traversal"
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || name.as_bytes()[0].is_ascii_digit()
    {
        return Err(format!(
            "invalid kernel identifier `{name}` in `{spec}`"
        ));
    }
    Ok((file, name))
}

/// Look up an audited Singularity kernel by `"<file>.sasm::<name>"`.
pub(crate) fn lookup_kernel(spec: &str) -> Option<&'static SingularityKernelContract> {
    AUDITED_KERNELS.iter().find(|k| k.id == spec)
}

pub(crate) fn audited_kernel_ids() -> Vec<&'static str> {
    AUDITED_KERNELS.iter().map(|k| k.id).collect()
}
