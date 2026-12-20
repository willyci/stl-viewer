use std::path::{Path, PathBuf};

/// 3D formats parsed by [`crate::load_model`].
pub const MESH_EXTS: &[&str] = &[
    "stl", "3mf", "obj", "gcode", "gco", "ply", "gltf", "glb", "dae", "fbx", "dxf",
];
/// Image and video formats.
pub const MEDIA_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "tiff", "tif", "svg", "bmp", "webp", "heic", "heif", "hif",
    "avif", "dcm", "dicom", "vti", "nii", "nii.gz", "webm", "mp4", "m4v", "mov", "wmv", "avi",
    "mkv",
];

/// Plain-text formats shown with line numbers.
pub const TEXT_EXTS: &[&str] = &[
    "txt",
    "text",
    "log",
    "nfo",
    "diz",
    "md",
    "markdown",
    "rst",
    "csv",
    "tsv",
    "json",
    "jsonc",
    "xml",
    "html",
    "htm",
    "xhtml",
    "css",
    "scss",
    "less",
    "js",
    "mjs",
    "cjs",
    "ts",
    "tsx",
    "jsx",
    "vue",
    "py",
    "pyw",
    "rs",
    "c",
    "h",
    "cpp",
    "hpp",
    "cc",
    "cxx",
    "cs",
    "java",
    "kt",
    "go",
    "rb",
    "php",
    "pl",
    "lua",
    "swift",
    "sh",
    "bash",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "sql",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "properties",
    "env",
    "srt",
    "vtt",
    "tex",
    "gitignore",
    "editorconfig",
    "makefile",
    "cmake",
    "gradle",
    "r",
    "m",
    "scad",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    Stl,
    ThreeMf,
    Obj,
    Gcode,
    /// Stanford PLY mesh.
    Ply,
    /// glTF 2.0 (.gltf, .glb).
    Gltf,
    /// COLLADA (.dae).
    Dae,
    /// Autodesk FBX (binary).
    Fbx,
    /// AutoCAD DXF (meshes, or a 2D/3D drawing shown as lines).
    Dxf,
    /// Static raster image: jpg, jpeg, png, bmp, tiff, tif, webp, heic, heif, hif, avif and
    /// medical images: DICOM (dcm, dicom), VTK image data (vti) and NIfTI (nii, nii.gz);
    /// volumes show their middle slice.
    Image,
    Gif,
    Svg,
    /// Played through Media Foundation: webm, mp4, m4v, mov, wmv, avi, mkv.
    Video,
    /// Plain text and source code, shown read-only with line numbers (see [`TEXT_EXTS`]).
    Text,
    /// Word documents: doc, docx, odt.
    Word,
    /// Spreadsheets: xls, xlsx, xlsm, xlsb, ods.
    Sheet,
    Pdf,
    Other,
}

impl FileKind {
    pub fn from_path(path: &Path) -> Self {
        match ext_lower(path).as_str() {
            "stl" => Self::Stl,
            "3mf" => Self::ThreeMf,
            "obj" => Self::Obj,
            "ply" => Self::Ply,
            "gltf" | "glb" => Self::Gltf,
            "dae" => Self::Dae,
            "fbx" => Self::Fbx,
            "dxf" => Self::Dxf,
            "gcode" | "gco" => Self::Gcode,
            "jpg" | "jpeg" | "png" | "bmp" | "tiff" | "tif" | "webp" | "heic" | "heif" | "hif"
            | "avif" | "dcm" | "dicom" | "vti" | "nii" | "nii.gz" => Self::Image,
            "gif" => Self::Gif,
            "svg" => Self::Svg,
            "webm" | "mp4" | "m4v" | "mov" | "wmv" | "avi" | "mkv" => Self::Video,
            "doc" | "docx" | "odt" => Self::Word,
            "xls" | "xlsx" | "xlsm" | "xlsb" | "ods" => Self::Sheet,
            "pdf" => Self::Pdf,
            e if TEXT_EXTS.contains(&e) => Self::Text,
            _ => Self::Other,
        }
    }

    pub fn is_mesh(self) -> bool {
        matches!(
            self,
            Self::Stl
                | Self::ThreeMf
                | Self::Obj
                | Self::Gcode
                | Self::Ply
                | Self::Gltf
                | Self::Dae
                | Self::Fbx
                | Self::Dxf
        )
    }

    pub fn is_media(self) -> bool {
        self.is_image() || self == Self::Video
    }

    /// Shown in the read-only document viewer: text, Word, spreadsheets and PDF.
    pub fn is_document(self) -> bool {
        matches!(self, Self::Text | Self::Word | Self::Sheet | Self::Pdf)
    }

    pub fn is_image(self) -> bool {
        matches!(self, Self::Image | Self::Gif | Self::Svg)
    }
}

/// Which files the browser lists (the "Show" dropdown).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileFilter {
    #[default]
    All,
    Models,
    Images,
    Videos,
    /// DICOM, VTI, NIfTI, TIFF, JPEG, BMP and GIF.
    Medical,
    /// Text files, Word, spreadsheets and PDF.
    Documents,
}

impl FileFilter {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Models,
        Self::Images,
        Self::Videos,
        Self::Medical,
        Self::Documents,
    ];

    pub fn accepts(self, path: &Path) -> bool {
        let kind = FileKind::from_path(path);
        match self {
            Self::All => kind.is_mesh() || kind.is_media() || kind.is_document(),
            Self::Models => kind.is_mesh(),
            Self::Images => kind.is_image(),
            Self::Videos => kind == FileKind::Video,
            Self::Medical => is_medical(path),
            Self::Documents => kind.is_document(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All files",
            Self::Models => "3D models",
            Self::Images => "Images",
            Self::Videos => "Videos",
            Self::Medical => "Medical images",
            Self::Documents => "Documents",
        }
    }

    /// Stable name for settings and the command line.
    pub fn key(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Models => "models",
            Self::Images => "images",
            Self::Videos => "videos",
            Self::Medical => "medical",
            Self::Documents => "docs",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.key() == key)
    }
}

/// Lower-cased extension without the dot ("" when there is none); `nii.gz` for gzipped
/// NIfTI files.
pub fn ext_lower(path: &Path) -> String {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if ext == "gz"
        && path
            .file_stem()
            .is_some_and(|s| s.to_string_lossy().to_lowercase().ends_with(".nii"))
    {
        return "nii.gz".into();
    }
    ext
}

/// Medical image formats (the "Medical images" filter): DICOM, VTI, NIfTI, TIFF, JPEG, BMP
/// and GIF (exported scans and ultrasound clips are often plain images).
pub fn is_medical(path: &Path) -> bool {
    matches!(
        ext_lower(path).as_str(),
        "dcm"
            | "dicom"
            | "vti"
            | "nii"
            | "nii.gz"
            | "tif"
            | "tiff"
            | "jpg"
            | "jpeg"
            | "bmp"
            | "gif"
    )
}

/// Whether a file should be listed under `filter`.
pub fn is_supported(path: &Path, filter: FileFilter) -> bool {
    filter.accepts(path)
}

/// Supported files directly inside `dir`, sorted by case-insensitive file name.
pub fn list_supported_files(dir: &Path, filter: FileFilter) -> std::io::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.path())
        .filter(|p| is_supported(p, filter))
        .collect();
    files.sort_by_cached_key(|p| sort_key(p));
    Ok(files)
}

/// Case-insensitive file-name key used for every file ordering in the app.
pub fn sort_key(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_case_insensitively() {
        assert_eq!(FileKind::from_path(Path::new("a/B.STL")), FileKind::Stl);
        assert_eq!(FileKind::from_path(Path::new("x.GcO")), FileKind::Gcode);
        assert_eq!(FileKind::from_path(Path::new("x.tif")), FileKind::Image);
        assert_eq!(FileKind::from_path(Path::new("x.WebP")), FileKind::Image);
        assert_eq!(FileKind::from_path(Path::new("x.mp4")), FileKind::Video);
        assert_eq!(FileKind::from_path(Path::new("noext")), FileKind::Other);
        assert!(is_supported(Path::new("m.3mf"), FileFilter::Models));
        for model in ["a.ply", "a.GLTF", "a.glb", "a.dae", "a.fbx", "a.DXF"] {
            assert!(
                is_supported(Path::new(model), FileFilter::Models),
                "{model}"
            );
            assert!(FileKind::from_path(Path::new(model)).is_mesh(), "{model}");
        }
        assert!(!is_supported(Path::new("m.png"), FileFilter::Models));
        assert!(is_supported(Path::new("m.png"), FileFilter::All));
        assert!(is_supported(Path::new("m.svg"), FileFilter::Images));
        assert!(!is_supported(Path::new("m.webm"), FileFilter::Images));
        assert!(is_supported(Path::new("m.mov"), FileFilter::Videos));
        assert!(!is_supported(Path::new("m.zzz"), FileFilter::All));
        assert!(is_supported(Path::new("m.txt"), FileFilter::All));
        for doc in [
            "a.TXT", "a.nfo", "a.js", "a.docx", "a.doc", "a.xlsx", "a.xls", "a.pdf",
        ] {
            assert!(is_supported(Path::new(doc), FileFilter::Documents), "{doc}");
            assert!(!is_supported(Path::new(doc), FileFilter::Images), "{doc}");
        }
        assert_eq!(FileKind::from_path(Path::new("x.PDF")), FileKind::Pdf);
        assert_eq!(FileKind::from_path(Path::new("x.xlsx")), FileKind::Sheet);
        assert_eq!(FileKind::from_path(Path::new("x.doc")), FileKind::Word);
        assert_eq!(FileKind::from_path(Path::new("x.html")), FileKind::Text);
        for medical in [
            "a.dcm", "a.DICOM", "a.vti", "a.nii", "a.nii.gz", "a.tif", "a.TIFF", "a.jpg", "a.jpeg",
            "a.bmp", "a.gif",
        ] {
            assert!(
                is_supported(Path::new(medical), FileFilter::Medical),
                "{medical}"
            );
            assert!(
                is_supported(Path::new(medical), FileFilter::Images),
                "{medical}"
            );
        }
        assert!(!is_supported(Path::new("a.png"), FileFilter::Medical));
        assert!(!is_supported(Path::new("a.gz"), FileFilter::All));
        assert_eq!(ext_lower(Path::new("brain.NII.GZ")), "nii.gz");
        for image in ["a.heic", "a.heif", "a.avif", "a.webp"] {
            assert!(
                is_supported(Path::new(image), FileFilter::Images),
                "{image}"
            );
        }
        for f in FileFilter::ALL {
            assert_eq!(FileFilter::from_key(f.key()), Some(f));
        }
    }
}
