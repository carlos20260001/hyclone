use crate::HeapCoordinates;

/// What kind of value an attribute holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeType {
    /// An integer.
    Int,
    /// A string.
    String,
    /// Raw bytes, stored inline or in the heap.
    Raw,
}

macro_rules! attribute_ids {
    ($($variant:ident = $id:literal, $name:literal, $kind:ident;)*) => {
        /// An attribute's identity. The numbering is the file format's.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub enum AttributeId {
            $(
                #[doc = concat!("`", $name, "`")]
                $variant = $id,
            )*
        }

        impl AttributeId {
            /// The id with number `id`, if the format defines one.
            #[must_use]
            pub const fn from_number(id: u64) -> Option<Self> {
                match id {
                    $( $id => Some(Self::$variant), )*
                    _ => None,
                }
            }

            /// The format's name for the id, for example `"dir:entry"`.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $( Self::$variant => $name, )*
                }
            }

            /// The type every value of this id has.
            #[must_use]
            pub const fn value_type(self) -> AttributeType {
                match self {
                    $( Self::$variant => AttributeType::$kind, )*
                }
            }
        }
    };
}

attribute_ids! {
    DirectoryEntry = 0, "dir:entry", String;
    FileType = 1, "file:type", Int;
    FilePermissions = 2, "file:permissions", Int;
    FileUser = 3, "file:user", String;
    FileGroup = 4, "file:group", String;
    FileAtime = 5, "file:atime", Int;
    FileMtime = 6, "file:mtime", Int;
    FileCrtime = 7, "file:crtime", Int;
    FileAtimeNanos = 8, "file:atime:nanos", Int;
    FileMtimeNanos = 9, "file:mtime:nanos", Int;
    FileCrtimeNanos = 10, "file:crtime:nanos", Int;
    FileAttribute = 11, "file:attribute", String;
    FileAttributeType = 12, "file:attribute:type", Int;
    Data = 13, "data", Raw;
    SymlinkPath = 14, "symlink:path", String;
    PackageName = 15, "package:name", String;
    PackageSummary = 16, "package:summary", String;
    PackageDescription = 17, "package:description", String;
    PackageVendor = 18, "package:vendor", String;
    PackagePackager = 19, "package:packager", String;
    PackageFlags = 20, "package:flags", Int;
    PackageArchitecture = 21, "package:architecture", Int;
    PackageVersionMajor = 22, "package:version.major", String;
    PackageVersionMinor = 23, "package:version.minor", String;
    PackageVersionMicro = 24, "package:version.micro", String;
    PackageVersionRevision = 25, "package:version.revision", Int;
    PackageCopyright = 26, "package:copyright", String;
    PackageLicense = 27, "package:license", String;
    PackageProvides = 28, "package:provides", String;
    PackageRequires = 29, "package:requires", String;
    PackageSupplements = 30, "package:supplements", String;
    PackageConflicts = 31, "package:conflicts", String;
    PackageFreshens = 32, "package:freshens", String;
    PackageReplaces = 33, "package:replaces", String;
    PackageResolvableOperator = 34, "package:resolvable.operator", Int;
    PackageChecksum = 35, "package:checksum", String;
    PackageVersionPreRelease = 36, "package:version.prerelease", String;
    PackageProvidesCompatible = 37, "package:provides.compatible", String;
    PackageUrl = 38, "package:url", String;
    PackageSourceUrl = 39, "package:source-url", String;
    PackageInstallPath = 40, "package:install-path", String;
    PackageBasePackage = 41, "package:base-package", String;
    PackageGlobalWritableFile = 42, "package:global-writable-file", String;
    PackageUserSettingsFile = 43, "package:user-settings-file", String;
    PackageWritableFileUpdateType = 44, "package:writable-file-update-type", Int;
    PackageSettingsFileTemplate = 45, "package:settings-file-template", String;
    PackageUser = 46, "package:user", String;
    PackageUserRealName = 47, "package:user.real-name", String;
    PackageUserHome = 48, "package:user.home", String;
    PackageUserShell = 49, "package:user.shell", String;
    PackageUserGroup = 50, "package:user.group", String;
    PackageGroup = 51, "package:group", String;
    PackagePostInstallScript = 52, "package:post-install-script", String;
    PackageIsWritableDirectory = 53, "package:is-writable-directory", Int;
    Package = 54, "package", String;
    PackagePreUninstallScript = 55, "package:pre-uninstall-script", String;
}

/// An integer value as stored: 1, 2, 4 or 8 big-endian bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntValue {
    /// The stored bytes, read as an unsigned big-endian number.
    pub bits: u64,
    /// How many bytes were stored.
    pub width: u8,
    /// Whether the file marked the value as signed.
    pub signed: bool,
}

impl IntValue {
    /// The value read as unsigned, which is how the C++ reader treats both
    /// signed and unsigned values.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.bits
    }

    /// The value with the sign of its width applied, when marked signed.
    #[must_use]
    pub const fn as_i64(self) -> i64 {
        if !self.signed || self.width >= 8 {
            return self.bits.cast_signed();
        }
        let shift = 64 - 8 * self.width as u32;
        (self.bits << shift).cast_signed() >> shift
    }
}

/// Raw bytes, stored in the attribute data itself or elsewhere in the heap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Raw {
    /// The bytes themselves.
    Inline(Vec<u8>),
    /// Where the bytes are in the uncompressed heap.
    Heap(HeapCoordinates),
}

/// An attribute's value. Strings are bytes: the format does not promise UTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// An integer.
    Int(IntValue),
    /// A string, already looked up when it came from the string table.
    String(Vec<u8>),
    /// Raw bytes.
    Raw(Raw),
}

/// One attribute and the attributes nested under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    /// What the attribute is.
    pub id: AttributeId,
    /// Its value.
    pub value: Value,
    /// Nested attributes.
    pub children: Vec<Attribute>,
}

impl Attribute {
    /// The first child with `id`.
    #[must_use]
    pub fn child(&self, id: AttributeId) -> Option<&Attribute> {
        self.children.iter().find(|c| c.id == id)
    }

    /// Every child with `id`.
    pub fn children_with(&self, id: AttributeId) -> impl Iterator<Item = &Attribute> {
        self.children.iter().filter(move |c| c.id == id)
    }

    /// The value as a string, if it is one.
    #[must_use]
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match &self.value {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// The value as an integer, if it is one.
    #[must_use]
    pub fn as_int(&self) -> Option<IntValue> {
        match self.value {
            Value::Int(v) => Some(v),
            _ => None,
        }
    }
}
