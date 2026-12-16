//! 给系统解码器和 AVKit 使用同一份色彩描述。字典只在创建解码会话时分配。
use objc2_core_foundation::{CFData, CFDictionary, CFRetained, CFString, CFType};
use objc2_core_media::*;

use crate::{ColorInfo, ColorPrimaries, MatrixCoefficients, TransferFunction};

pub(super) fn extensions(atoms: &CFDictionary<CFString, CFType>, color: ColorInfo) -> CFRetained<CFDictionary<CFString, CFType>> {
    let mastering = color.hdr.mastering.map(|m| CFData::from_bytes(&m.bytes()));
    let light = (color.hdr.max_cll.is_some() || color.hdr.max_fall.is_some()).then(|| CFData::from_bytes(&color.hdr.light_bytes()));
    // SAFETY: 所有键和字符串值都是系统导出的常量。字典会持有每个值。
    unsafe {
        let mut keys = Vec::with_capacity(6);
        let mut values: Vec<&CFType> = Vec::with_capacity(6);
        keys.push(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms);
        values.push(atoms);
        let primaries = match color.primaries {
            ColorPrimaries::Bt709 | ColorPrimaries::Unspecified => kCMFormatDescriptionColorPrimaries_ITU_R_709_2,
            ColorPrimaries::Bt601 => kCMFormatDescriptionColorPrimaries_SMPTE_C,
            ColorPrimaries::Bt2020 => kCMFormatDescriptionColorPrimaries_ITU_R_2020,
            ColorPrimaries::DisplayP3 => kCMFormatDescriptionColorPrimaries_P3_D65,
        };
        keys.push(kCMFormatDescriptionExtension_ColorPrimaries);
        values.push(primaries);
        let transfer = match color.transfer {
            TransferFunction::Pq => kCMFormatDescriptionTransferFunction_SMPTE_ST_2084_PQ,
            TransferFunction::Hlg => kCMFormatDescriptionTransferFunction_ITU_R_2100_HLG,
            TransferFunction::Linear => kCMFormatDescriptionTransferFunction_Linear,
            TransferFunction::Srgb => kCMFormatDescriptionTransferFunction_sRGB,
            TransferFunction::Bt709 | TransferFunction::Unspecified => kCMFormatDescriptionTransferFunction_ITU_R_709_2,
        };
        keys.push(kCMFormatDescriptionExtension_TransferFunction);
        values.push(transfer);
        let matrix = match color.matrix {
            MatrixCoefficients::Bt709 => Some(kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2),
            MatrixCoefficients::Bt601 => Some(kCMFormatDescriptionYCbCrMatrix_ITU_R_601_4),
            MatrixCoefficients::Bt2020 => Some(kCMFormatDescriptionYCbCrMatrix_ITU_R_2020),
            MatrixCoefficients::Identity | MatrixCoefficients::Unspecified => None,
        };
        if let Some(matrix) = matrix {
            keys.push(kCMFormatDescriptionExtension_YCbCrMatrix);
            values.push(matrix);
        }
        if let Some(m) = &mastering {
            keys.push(kCMFormatDescriptionExtension_MasteringDisplayColorVolume);
            values.push(m);
        }
        if let Some(l) = &light {
            keys.push(kCMFormatDescriptionExtension_ContentLightLevelInfo);
            values.push(l);
        }
        CFDictionary::from_slices(&keys, &values)
    }
}
