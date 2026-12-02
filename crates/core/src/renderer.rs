//! What a game renders with: its graphics API, and whether it's a 32 or
//! 64-bit program. Together they decide which ReShade build goes into the
//! game folder, under which name, and whether it needs d3dcompiler_47.
//!
//! A game's file can set either (`api:`, `bits:`). What it leaves out comes
//! from an earlier install into the same folder, so an install never moves
//! by itself, and otherwise from the game's exe.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::pe;
pub use crate::pe::Bitness;
use crate::platform::Os;

/// Which graphics API a game uses. Game files write it as `api: dxgi`,
/// `d3d9`, `opengl` or `vulkan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphicsApi {
    /// Direct3D 10, 11 or 12, which ReShade hooks as `dxgi.dll`.
    Dxgi,
    D3d9,
    OpenGl,
    Vulkan,
    /// None of them: the exe loads its renderer some other way.
    #[serde(skip_deserializing)]
    Unknown,
}

impl GraphicsApi {
    /// The API an exe uses, going by the DLLs it imports.
    pub fn of(imports: &[String]) -> Self {
        let has = |names: &[&str]| imports.iter().any(|dll| names.contains(&dll.as_str()));
        if has(&[
            "dxgi.dll",
            "d3d11.dll",
            "d3d12.dll",
            "d3d10.dll",
            "d3d10_1.dll",
        ]) {
            GraphicsApi::Dxgi
        } else if has(&["d3d9.dll"]) {
            GraphicsApi::D3d9
        } else if has(&["vulkan-1.dll"]) {
            GraphicsApi::Vulkan
        } else if has(&["opengl32.dll"]) {
            GraphicsApi::OpenGl
        } else {
            GraphicsApi::Unknown
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            GraphicsApi::Dxgi => "Direct3D 10/11/12",
            GraphicsApi::D3d9 => "Direct3D 9",
            GraphicsApi::OpenGl => "OpenGL",
            GraphicsApi::Vulkan => "Vulkan",
            GraphicsApi::Unknown => "unknown",
        }
    }

    /// How a game's file writes it.
    pub fn key(self) -> &'static str {
        match self {
            GraphicsApi::Dxgi => "dxgi",
            GraphicsApi::D3d9 => "d3d9",
            GraphicsApi::OpenGl => "opengl",
            GraphicsApi::Vulkan => "vulkan",
            GraphicsApi::Unknown => "unknown",
        }
    }

    /// The name ReShade takes in the game folder, which is the system DLL it
    /// stands in for: the game loads it from its own folder first. `None`
    /// where ReShade isn't a DLL next to the game (Vulkan) or the API isn't
    /// known.
    pub fn reshade_dll(self) -> Option<&'static str> {
        match self {
            GraphicsApi::Dxgi => Some("dxgi.dll"),
            GraphicsApi::D3d9 => Some("d3d9.dll"),
            GraphicsApi::OpenGl => Some("opengl32.dll"),
            GraphicsApi::Vulkan | GraphicsApi::Unknown => None,
        }
    }

    /// The API ReShade was installed for under `dll`, the other way round
    /// from [`GraphicsApi::reshade_dll`].
    pub fn from_reshade_dll(dll: &str) -> Option<Self> {
        [GraphicsApi::Dxgi, GraphicsApi::D3d9, GraphicsApi::OpenGl]
            .into_iter()
            .find(|api| {
                api.reshade_dll()
                    .is_some_and(|name| name.eq_ignore_ascii_case(dll))
            })
    }

    /// Why lzshade can't install ReShade for a game using this API, if it
    /// can't.
    pub fn refusal(self) -> Option<&'static str> {
        (self == GraphicsApi::Vulkan).then(|| vulkan_refusal(Os::CURRENT))
    }

    /// Whether ReShade compiles its shaders for this API with
    /// d3dcompiler_47: it does for Direct3D, and uses GLSL and SPIR-V for
    /// OpenGL and Vulkan.
    pub fn needs_d3dcompiler(self) -> bool {
        matches!(self, GraphicsApi::Dxgi | GraphicsApi::D3d9)
    }

    /// Whether ReShade runs compute shaders for this API. It refuses them
    /// for Direct3D 9 and 10; Direct3D 10 shares `dxgi` with 11 and 12,
    /// which can, so it counts as able.
    pub fn runs_compute_shaders(self) -> bool {
        matches!(
            self,
            GraphicsApi::Dxgi | GraphicsApi::OpenGl | GraphicsApi::Vulkan
        )
    }
}

/// Why lzshade doesn't install ReShade for Vulkan games on `os`.
///
/// ReShade hooks Vulkan as a Vulkan layer registered in the Windows
/// registry, not as a DLL next to the game. Under Wine and Proton a game's
/// Vulkan calls go to Linux's own Vulkan loader, which never reads that
/// registry. On Windows the layer loads into every Vulkan program the user
/// runs, which lzshade leaves to ReShade's own installer.
pub fn vulkan_refusal(os: Os) -> &'static str {
    match os {
        Os::Linux => {
            "lzshade can't install ReShade for a Vulkan game under Wine or Proton: ReShade \
             hooks Vulkan as a Windows Vulkan layer, and Wine passes the game's Vulkan calls \
             to Linux's own Vulkan loader, which doesn't load Windows layers. vkBasalt, a \
             Linux Vulkan layer, works instead. If the game can also run on Direct3D or \
             OpenGL, start it that way and set `api:` in its file"
        }
        Os::Windows => {
            "lzshade doesn't install ReShade for Vulkan games: ReShade hooks Vulkan as a \
             Vulkan layer registered for every program, not as a DLL next to the game, so \
             that's left to ReShade's own installer. If the game can also run on Direct3D \
             or OpenGL, start it that way and set `api:` in its file"
        }
    }
}

/// Where a game's API or bitness came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Origin {
    /// The game's file sets it.
    File,
    /// What lzshade installed into this game folder before.
    Installed,
    /// Read from the game's exe.
    Exe,
    /// The exe imports no graphics API, so lzshade went with Direct3D
    /// 10–12, as it did before it knew others.
    Assumed,
}

impl Origin {
    pub fn describe(self) -> &'static str {
        match self {
            Origin::File => "set in the game's file",
            Origin::Installed => "as installed",
            Origin::Exe => "read from the exe",
            Origin::Assumed => "assumed",
        }
    }
}

/// A game's API and bitness, and where each came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Renderer {
    pub api: GraphicsApi,
    pub api_from: Origin,
    pub bits: Bitness,
    pub bits_from: Origin,
    /// What the exe reads as, when it was read. Shown when an earlier
    /// install is kept and no longer matches it.
    pub exe_api: Option<GraphicsApi>,
    pub exe_bits: Option<Bitness>,
}

impl Renderer {
    /// Works out a game's API and bitness: the game file's `file_api` and
    /// `file_bits` first, then what an earlier install into this folder
    /// used (`installed`), then what the exe at `exe` reads as. The exe is
    /// only read when the file doesn't set both.
    pub fn resolve(
        file_api: Option<GraphicsApi>,
        file_bits: Option<Bitness>,
        installed: Option<(GraphicsApi, Bitness)>,
        exe: &Path,
    ) -> Result<Self> {
        let read_exe = file_api.is_none() || file_bits.is_none();
        // Imports that can't be read (a packed exe, say) only leave the API
        // unknown; bitness comes from the headers, which every exe has.
        let exe_api = read_exe.then(|| {
            pe::imports(exe).map_or(GraphicsApi::Unknown, |imports| GraphicsApi::of(&imports))
        });
        let exe_bits = read_exe.then(|| pe::bitness(exe));

        let (api, api_from) = match (file_api, installed, exe_api) {
            (Some(api), _, _) => (api, Origin::File),
            (None, Some((api, _)), _) => (api, Origin::Installed),
            (None, None, Some(GraphicsApi::Unknown) | None) => (GraphicsApi::Dxgi, Origin::Assumed),
            (None, None, Some(api)) => (api, Origin::Exe),
        };
        let (bits, bits_from) = match (file_bits, installed) {
            (Some(bits), _) => (bits, Origin::File),
            (None, Some((_, bits))) => (bits, Origin::Installed),
            (None, None) => match exe_bits {
                Some(Ok(bits)) => (bits, Origin::Exe),
                Some(Err(err)) => {
                    return Err(err).with_context(|| {
                        format!(
                            "couldn't tell whether {} is 32 or 64-bit; set `bits:` in the \
                             game's file",
                            exe.display()
                        )
                    });
                }
                None => unreachable!("the exe is read when the file doesn't set `bits`"),
            },
        };
        Ok(Renderer {
            api,
            api_from,
            bits,
            bits_from,
            exe_api,
            exe_bits: exe_bits.and_then(Result::ok),
        })
    }

    /// The name ReShade takes in the game folder, or why lzshade can't
    /// install it for this game.
    pub fn reshade_dll(&self) -> Result<&'static str> {
        match (self.api.refusal(), self.api.reshade_dll()) {
            (Some(why), _) => Err(anyhow!(why)),
            (None, Some(dll)) => Ok(dll),
            (None, None) => Err(anyhow!("lzshade doesn't know which DLL ReShade needs here")),
        }
    }

    /// What the exe reads as, when an earlier install is kept and that
    /// no longer matches it, as the `api:` and `bits:` lines that would
    /// switch to it.
    pub fn exe_disagrees(&self) -> Option<String> {
        let mut settings = Vec::new();
        if let (Origin::Installed, Some(api)) = (self.api_from, self.exe_api)
            && api != self.api
            && api != GraphicsApi::Unknown
        {
            settings.push(format!("`api: {}`", api.key()));
        }
        if let (Origin::Installed, Some(bits)) = (self.bits_from, self.exe_bits)
            && bits != self.bits
        {
            settings.push(format!("`bits: {}`", u32::from(bits)));
        }
        (!settings.is_empty()).then(|| settings.join(" and "))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::pe::tests::fake_exe;

    #[test]
    fn tells_graphics_apis_apart() {
        let api = |dlls: &[&str]| {
            GraphicsApi::of(&dlls.iter().map(|d| d.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(api(&["kernel32.dll", "d3d11.dll"]), GraphicsApi::Dxgi);
        assert_eq!(api(&["d3d12.dll", "vulkan-1.dll"]), GraphicsApi::Dxgi);
        assert_eq!(api(&["d3d9.dll"]), GraphicsApi::D3d9);
        assert_eq!(api(&["opengl32.dll"]), GraphicsApi::OpenGl);
        assert_eq!(api(&["vulkan-1.dll", "opengl32.dll"]), GraphicsApi::Vulkan);
        assert_eq!(api(&["kernel32.dll"]), GraphicsApi::Unknown);
    }

    #[test]
    fn names_reshades_dll_for_each_api() {
        assert_eq!(GraphicsApi::Dxgi.reshade_dll(), Some("dxgi.dll"));
        assert_eq!(GraphicsApi::D3d9.reshade_dll(), Some("d3d9.dll"));
        assert_eq!(GraphicsApi::OpenGl.reshade_dll(), Some("opengl32.dll"));
        assert_eq!(GraphicsApi::Vulkan.reshade_dll(), None);
        assert_eq!(GraphicsApi::Unknown.reshade_dll(), None);
        for api in [GraphicsApi::Dxgi, GraphicsApi::D3d9, GraphicsApi::OpenGl] {
            assert_eq!(
                GraphicsApi::from_reshade_dll(api.reshade_dll().unwrap()),
                Some(api)
            );
        }
        assert_eq!(
            GraphicsApi::from_reshade_dll("OPENGL32.DLL"),
            Some(GraphicsApi::OpenGl)
        );
        assert_eq!(GraphicsApi::from_reshade_dll("d3d11.dll"), None);
        assert!(GraphicsApi::D3d9.needs_d3dcompiler());
        assert!(!GraphicsApi::OpenGl.needs_d3dcompiler());
    }

    /// A scratch folder holding `exe`, written as a fake PE.
    fn exe_in(
        name: &str,
        bits: Bitness,
        imports: &[&str],
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "lzshade-test-renderer-{name}-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("game.exe");
        fs::write(&exe, fake_exe(bits, imports, &[])).unwrap();
        (dir, exe)
    }

    #[test]
    fn reads_what_the_file_leaves_out_from_the_exe() {
        let (dir, exe) = exe_in("detect", Bitness::Bits32, &["kernel32.dll", "d3d9.dll"]);
        let detected = Renderer::resolve(None, None, None, &exe).unwrap();
        assert_eq!(
            (
                detected.api,
                detected.api_from,
                detected.bits,
                detected.bits_from
            ),
            (GraphicsApi::D3d9, Origin::Exe, Bitness::Bits32, Origin::Exe)
        );
        assert_eq!(detected.reshade_dll().unwrap(), "d3d9.dll");

        // The file wins over the exe, setting by setting.
        let mixed = Renderer::resolve(Some(GraphicsApi::OpenGl), None, None, &exe).unwrap();
        assert_eq!(
            (mixed.api, mixed.api_from, mixed.bits, mixed.bits_from),
            (
                GraphicsApi::OpenGl,
                Origin::File,
                Bitness::Bits32,
                Origin::Exe
            )
        );

        // With both set, the exe isn't read at all, so it needn't be one.
        let missing = dir.join("not-there.exe");
        let both = Renderer::resolve(
            Some(GraphicsApi::Dxgi),
            Some(Bitness::Bits64),
            None,
            &missing,
        )
        .unwrap();
        assert_eq!(
            (both.api_from, both.bits_from),
            (Origin::File, Origin::File)
        );
        assert_eq!(both.exe_api, None);
        let err = format!(
            "{:#}",
            Renderer::resolve(None, None, None, &missing).unwrap_err()
        );
        assert!(err.contains("set `bits:`"), "{err}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keeps_what_was_installed_unless_the_file_says_otherwise() {
        let (dir, exe) = exe_in("installed", Bitness::Bits64, &["opengl32.dll"]);
        // An install from before lzshade knew other APIs was dxgi.dll,
        // 64-bit, and stays so even though the exe reads as OpenGL.
        let installed = Some((GraphicsApi::Dxgi, Bitness::Bits64));
        let kept = Renderer::resolve(None, None, installed, &exe).unwrap();
        assert_eq!(
            (kept.api, kept.api_from, kept.bits, kept.bits_from),
            (
                GraphicsApi::Dxgi,
                Origin::Installed,
                Bitness::Bits64,
                Origin::Installed
            )
        );
        assert_eq!(kept.exe_disagrees().as_deref(), Some("`api: opengl`"));

        let switched = Renderer::resolve(Some(GraphicsApi::OpenGl), None, installed, &exe).unwrap();
        assert_eq!(
            (switched.api, switched.api_from),
            (GraphicsApi::OpenGl, Origin::File)
        );
        assert_eq!(switched.exe_disagrees(), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn assumes_dxgi_when_the_exe_imports_no_api() {
        let (dir, exe) = exe_in(
            "unknown",
            Bitness::Bits64,
            &["kernel32.dll", "UnityPlayer.dll"],
        );
        let assumed = Renderer::resolve(None, None, None, &exe).unwrap();
        assert_eq!(
            (assumed.api, assumed.api_from, assumed.exe_api),
            (
                GraphicsApi::Dxgi,
                Origin::Assumed,
                Some(GraphicsApi::Unknown)
            )
        );
        assert_eq!(assumed.reshade_dll().unwrap(), "dxgi.dll");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_vulkan() {
        let (dir, exe) = exe_in("vulkan", Bitness::Bits64, &["vulkan-1.dll"]);
        let vulkan = Renderer::resolve(None, None, None, &exe).unwrap();
        assert_eq!(vulkan.api, GraphicsApi::Vulkan);
        let err = vulkan.reshade_dll().unwrap_err().to_string();
        assert!(err.contains("Vulkan"), "{err}");
        assert!(vulkan_refusal(Os::Linux).contains("vkBasalt"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
