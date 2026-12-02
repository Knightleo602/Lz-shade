// Stand-in for ReShade's dxgi.dll: the add-on API exports, backed by the
// ReShade.ini next to this DLL, with log messages and whatever the add-on
// draws printed to stdout. host.cpp drives it like the game would.
#include <windows.h>
#define ImTextureID ImU64
#include <imgui.h>
#include <reshade.hpp>

#include <cstdarg>
#include <cstdio>
#include <cstring>
#include <string>

static void *g_callbacks[512];
static ULONGLONG g_start = GetTickCount64();

static unsigned long long ms() { return GetTickCount64() - g_start; }

static const char *ini_path()
{
	static char path[MAX_PATH * 4];
	if (!path[0])
	{
		HMODULE self = nullptr;
		GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
			reinterpret_cast<LPCSTR>(&ini_path), &self);
		GetModuleFileNameA(self, path, sizeof(path));
		strcpy(strrchr(path, '\\') + 1, "ReShade.ini");
	}
	return path;
}

// Just enough of ImGui to see what the add-on draws.
namespace fake_imgui
{
	std::string frame, last_frame;
	bool drew = false;

	ImGuiIO &GetIO()
	{
		alignas(ImGuiIO) static char storage[sizeof(ImGuiIO)];
		ImGuiIO &io = *reinterpret_cast<ImGuiIO *>(storage);
		io.DisplaySize = ImVec2(2560.0f, 1080.0f);
		return io;
	}
	bool Begin(const char *name, bool *, ImGuiWindowFlags) { drew = true; frame += std::string("[") + name + "] "; return true; }
	void End() {}
	void TextUnformatted(const char *text, const char *) { frame += text; frame += " | "; }
	void TextDisabledV(const char *fmt, va_list args)
	{
		char buffer[1024];
		vsnprintf(buffer, sizeof(buffer), fmt, args);
		frame += buffer;
		frame += " | ";
	}
	void ProgressBar(float fraction, const ImVec2 &, const char *)
	{
		char buffer[32];
		snprintf(buffer, sizeof(buffer), "[%3d%%]", static_cast<int>(fraction * 100));
		frame += buffer;
	}
	void SetNextWindowPos(const ImVec2 &, ImGuiCond, const ImVec2 &) {}
	void SetNextWindowBgAlpha(float) {}
	long long noop() { return 0; }
}

extern "C"
{
	__declspec(dllexport) bool ReShadeRegisterAddon(void *, uint32_t version) { return version <= 20; }
	__declspec(dllexport) void ReShadeUnregisterAddon(void *) {}
	__declspec(dllexport) const void *ReShadeGetImGuiFunctionTable(uint32_t version)
	{
		static imgui_function_table table;
		void **slots = reinterpret_cast<void **>(&table);
		for (size_t i = 0; i < sizeof(table) / sizeof(void *); ++i)
			slots[i] = reinterpret_cast<void *>(&fake_imgui::noop);
		table.GetIO = &fake_imgui::GetIO;
		table.Begin = &fake_imgui::Begin;
		table.End = &fake_imgui::End;
		table.TextUnformatted = &fake_imgui::TextUnformatted;
		table.TextDisabledV = &fake_imgui::TextDisabledV;
		table.ProgressBar = &fake_imgui::ProgressBar;
		table.SetNextWindowPos = &fake_imgui::SetNextWindowPos;
		table.SetNextWindowBgAlpha = &fake_imgui::SetNextWindowBgAlpha;
		return version == 19250 ? &table : nullptr;
	}
	__declspec(dllexport) void ReShadeRegisterEvent(reshade::addon_event event, void *callback) { g_callbacks[static_cast<int>(event)] = callback; }
	__declspec(dllexport) void ReShadeUnregisterEvent(reshade::addon_event event, void *) { g_callbacks[static_cast<int>(event)] = nullptr; }
	__declspec(dllexport) void ReShadeRegisterOverlay(const char *, void *) {}
	__declspec(dllexport) void ReShadeUnregisterOverlay(const char *, void *) {}
	__declspec(dllexport) bool ReShadeGetConfigValue(void *, void *, const char *section, const char *key, char *value, size_t *size)
	{
		char buffer[4096];
		const DWORD length = GetPrivateProfileStringA(section, key, "\x01", buffer, sizeof(buffer), ini_path());
		if (buffer[0] == '\x01')
			return false;
		if (value != nullptr && *size != 0)
		{
			strncpy(value, buffer, *size);
			value[*size - 1] = '\0';
		}
		*size = length + 1;
		return true;
	}
	__declspec(dllexport) void ReShadeSetConfigValue(void *, void *, const char *section, const char *key, const char *value)
	{
		WritePrivateProfileStringA(section, key, value, ini_path());
	}
	__declspec(dllexport) void ReShadeLogMessage(void *, int level, const char *message)
	{
		printf("[log %5llu ms]%s %s\n", ms(), level <= 2 ? " (warning/error)" : "", message);
		fflush(stdout);
	}

	// Called by the host where ReShade sets up its effect runtime; ReShade
	// loads shaders on the frame after this returns.
	__declspec(dllexport) void FakeInitRuntime(reshade::api::effect_runtime *runtime)
	{
		printf("[reshade %5llu ms] runtime set up, calling init_effect_runtime\n", ms());
		fflush(stdout);
		if (auto callback = reinterpret_cast<void (*)(reshade::api::effect_runtime *)>(g_callbacks[static_cast<int>(reshade::addon_event::init_effect_runtime)]))
			callback(runtime);
		printf("[reshade %5llu ms] init_effect_runtime returned; loading shaders now\n", ms());
		fflush(stdout);
	}

	// Called by the host once per simulated frame, like ReShade's draw_gui.
	__declspec(dllexport) void FakeFrame(reshade::api::effect_runtime *runtime)
	{
		fake_imgui::frame.clear();
		fake_imgui::drew = false;
		if (auto callback = reinterpret_cast<void (*)(reshade::api::effect_runtime *)>(g_callbacks[static_cast<int>(reshade::addon_event::reshade_overlay)]))
			callback(runtime);
		if (fake_imgui::frame != fake_imgui::last_frame)
		{
			printf("[window %5llu ms] %s\n", ms(), fake_imgui::drew ? fake_imgui::frame.c_str() : "(hidden)");
			fflush(stdout);
			fake_imgui::last_frame = fake_imgui::frame;
		}
	}
}
