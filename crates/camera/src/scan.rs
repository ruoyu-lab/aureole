//! 认码：从一张图里找出二维码和条码（用 ZXing 的 Rust 移植 `rxing`）。一张图里有几个都找出来。

use std::collections::HashSet;

use aureole_core::RgbaImage;
use rxing::common::HybridBinarizer;
use rxing::multi::{GenericMultipleBarcodeReader, MultipleBarcodeReader};
use rxing::{BarcodeFormat, BinaryBitmap, DecodeHints, Luma8Source, MultiFormatReader, RXingResult};

/// 码的种类
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CodeFormat {
    /// 二维码
    QrCode,
    /// Data Matrix（小标签、零件上常见）
    DataMatrix,
    /// Aztec（车票、登机牌）
    Aztec,
    /// PDF417（证件、登机牌）
    Pdf417,
    /// EAN-13（商品条码）
    Ean13,
    /// EAN-8
    Ean8,
    /// UPC-A
    UpcA,
    /// UPC-E
    UpcE,
    /// Code 128（物流）
    Code128,
    /// Code 39
    Code39,
    /// Code 93
    Code93,
    /// Codabar
    Codabar,
    /// ITF（交叉二五码）
    Itf,
    /// 别的（MaxiCode、RSS 这些）
    Other,
}

impl CodeFormat {
    /// 认得的所有种类（[`Scanner::formats`] 没限制时就是这些）
    pub const ALL: [CodeFormat; 13] = [
        Self::QrCode,
        Self::DataMatrix,
        Self::Aztec,
        Self::Pdf417,
        Self::Ean13,
        Self::Ean8,
        Self::UpcA,
        Self::UpcE,
        Self::Code128,
        Self::Code39,
        Self::Code93,
        Self::Codabar,
        Self::Itf,
    ];

    fn barcode(self) -> Option<BarcodeFormat> {
        Some(match self {
            Self::QrCode => BarcodeFormat::QR_CODE,
            Self::DataMatrix => BarcodeFormat::DATA_MATRIX,
            Self::Aztec => BarcodeFormat::AZTEC,
            Self::Pdf417 => BarcodeFormat::PDF_417,
            Self::Ean13 => BarcodeFormat::EAN_13,
            Self::Ean8 => BarcodeFormat::EAN_8,
            Self::UpcA => BarcodeFormat::UPC_A,
            Self::UpcE => BarcodeFormat::UPC_E,
            Self::Code128 => BarcodeFormat::CODE_128,
            Self::Code39 => BarcodeFormat::CODE_39,
            Self::Code93 => BarcodeFormat::CODE_93,
            Self::Codabar => BarcodeFormat::CODABAR,
            Self::Itf => BarcodeFormat::ITF,
            Self::Other => return None,
        })
    }

    fn from_barcode(format: &BarcodeFormat) -> Self {
        Self::ALL.into_iter().find(|f| f.barcode().as_ref() == Some(format)).unwrap_or(Self::Other)
    }
}

/// 认出来的一个码
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ScannedCode {
    /// 码里的文字（网址、商品号……）
    pub text: String,
    /// 种类
    pub format: CodeFormat,
    /// 码在图里的位置：几个角或者定位点（图片的像素；相机画面里认出来的是画面元素里的逻辑像素），
    /// 二维码是三个定位点加一个角，条码是两头；不知道时是空的
    pub corners: Vec<[f32; 2]>,
}

impl ScannedCode {
    /// 按文字和种类建（测试、模拟用）
    pub fn new(text: impl Into<String>, format: CodeFormat) -> Self {
        Self { text: text.into(), format, corners: Vec::new() }
    }
}

/// 认码的设置：认哪几种、要不要多花时间找。默认认所有种类、多花时间（一张图慢一点，认得出更多）
///
/// ```no_run
/// use aureole_camera::{CodeFormat, Scanner};
/// # let picture = aureole::RgbaImage::new(1, 1, vec![0; 4]);
/// let codes = Scanner::new().formats(&[CodeFormat::QrCode]).scan(&picture);
/// for code in codes {
///     println!("{:?}：{}", code.format, code.text);
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scanner {
    formats: Vec<CodeFormat>,
    try_harder: bool,
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new()
    }
}

impl Scanner {
    /// 认所有种类，多花时间找
    pub fn new() -> Self {
        Self { formats: Vec::new(), try_harder: true }
    }

    /// 只认这几种（快一些，也不会把别的东西错认成条码）；空的是所有种类
    pub fn formats(mut self, formats: &[CodeFormat]) -> Self {
        self.formats = formats.to_vec();
        self
    }

    /// 要不要多花时间找（旋转、模糊、小的码）。相机画面一秒好几帧，可以关掉换速度
    pub fn try_harder(mut self, try_harder: bool) -> Self {
        self.try_harder = try_harder;
        self
    }

    /// 只认的种类；空的是所有种类
    pub fn allowed(&self) -> &[CodeFormat] {
        &self.formats
    }

    /// 这一种认不认
    pub fn accepts(&self, format: CodeFormat) -> bool {
        self.formats.is_empty() || self.formats.contains(&format)
    }

    /// 在一张图里找码。没有时是空的
    pub fn scan(&self, image: &RgbaImage) -> Vec<ScannedCode> {
        let pixels = image.pixels.as_ref();
        if image.width == 0 || image.height == 0 || pixels.len() < image.width as usize * image.height as usize * 4 {
            return Vec::new();
        }
        // 按亮度换成灰度（透明的地方当成白底）
        let luma: Vec<u8> = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                let alpha = u32::from(p[3]);
                let gray = (u32::from(p[0]) * 299 + u32::from(p[1]) * 587 + u32::from(p[2]) * 114) / 1000;
                ((gray * alpha + 255 * (255 - alpha)) / 255) as u8
            })
            .collect();
        self.scan_luma(luma, image.width, image.height)
    }

    /// 在灰度图（每个像素一个字节，一行接一行）里找码
    pub fn scan_luma(&self, luma: Vec<u8>, width: u32, height: u32) -> Vec<ScannedCode> {
        let Ok(source) = Luma8Source::new(luma, width, height) else { return Vec::new() };
        let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(source));
        let mut hints = DecodeHints { TryHarder: Some(self.try_harder), AlsoInverted: Some(self.try_harder), ..DecodeHints::default() };
        let possible: HashSet<BarcodeFormat> = self.formats.iter().filter_map(|format| format.barcode()).collect();
        if !possible.is_empty() {
            hints.PossibleFormats = Some(possible);
        }
        let mut reader = GenericMultipleBarcodeReader::new(MultiFormatReader::default());
        let results: Vec<RXingResult> = reader.decode_multiple_with_hints(&mut bitmap, &hints).unwrap_or_default();
        let mut codes: Vec<ScannedCode> = Vec::new();
        for result in results {
            let code = ScannedCode {
                text: result.getText().to_owned(),
                format: CodeFormat::from_barcode(result.getBarcodeFormat()),
                corners: result.getPoints().iter().map(|p| [p.x, p.y]).collect(),
            };
            if self.accepts(code.format) && !codes.iter().any(|c| c.text == code.text && c.format == code.format) {
                codes.push(code);
            }
        }
        codes
    }
}

/// 在一张图里找二维码和条码（所有种类）：选的照片、截图、剪贴板里的图。见 [`Scanner`]
pub fn scan_codes(image: &RgbaImage) -> Vec<ScannedCode> {
    Scanner::new().scan(image)
}
