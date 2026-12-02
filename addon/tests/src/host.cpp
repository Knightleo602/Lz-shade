// Stands in for the game: loads the stand-in ReShade and the add-on (as the
// game creates its device), waits DEVICE_MS, then has ReShade set up its
// effect runtime, which the add-on may hold. Then runs ~60 frames a second
// so the add-on can show its result. Every SHOT_MS while the add-on's
// progress window is up, saves a picture of it as shot-N.bmp. With RELOAD
// set to 1, the game first makes and releases a throwaway device, so
// ReShade unloads the add-on and loads it again.
//
// Usage: host.exe [RUN_SECONDS] [DEVICE_MS] [SHOT_MS] [RELOAD]
#include <windows.h>
#define ImTextureID ImU64
#include <imgui.h>
#include <reshade.hpp>
#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <string>

#include "fake_runtime.hpp"

static ULONGLONG g_start = GetTickCount64();

static void save_shot(HWND window, int n)
{
	RECT rect;
	GetClientRect(window, &rect);
	const int width = rect.right, height = rect.bottom;
	const HDC screen = GetDC(nullptr);
	const HDC dc = CreateCompatibleDC(screen);
	BITMAPINFO info = {};
	info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
	info.bmiHeader.biWidth = width;
	info.bmiHeader.biHeight = -height;
	info.bmiHeader.biPlanes = 1;
	info.bmiHeader.biBitCount = 32;
	info.bmiHeader.biCompression = BI_RGB;
	void *bits = nullptr;
	const HBITMAP bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &bits, nullptr, 0);
	SelectObject(dc, bitmap);
	const BOOL printed = PrintWindow(window, dc, PW_CLIENTONLY);
	GdiFlush();

	char name[32];
	snprintf(name, sizeof(name), "shot-%d.bmp", n);
	FILE *file = fopen(name, "wb");
	BITMAPFILEHEADER header = {};
	header.bfType = 0x4D42;
	header.bfOffBits = sizeof(BITMAPFILEHEADER) + sizeof(BITMAPINFOHEADER);
	header.bfSize = header.bfOffBits + width * height * 4;
	fwrite(&header, sizeof(header), 1, file);
	fwrite(&info.bmiHeader, sizeof(BITMAPINFOHEADER), 1, file);
	fwrite(bits, 4, static_cast<size_t>(width) * height, file);
	fclose(file);
	printf("[host  %5llu ms] saved %s (%dx%d, PrintWindow %s)\n", GetTickCount64() - g_start, name, width, height, printed ? "ok" : "failed");
	fflush(stdout);

	DeleteObject(bitmap);
	DeleteDC(dc);
	ReleaseDC(nullptr, screen);
}

static DWORD WINAPI shooter(LPVOID period)
{
	int saved = 0;
	for (int i = 0; i < 400 && saved < 6; ++i)
	{
		Sleep(static_cast<DWORD>(reinterpret_cast<UINT_PTR>(period)));
		const HWND window = FindWindowW(L"lzshade_progress", nullptr);
		if (window != nullptr && IsWindowVisible(window))
			save_shot(window, saved++);
	}
	return 0;
}

static void pump()
{
	MSG message;
	while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE))
		DispatchMessageW(&message);
}

int main(int argc, char **argv)
{
	const ULONGLONG run_ms = (argc > 1 ? atoi(argv[1]) : 15) * 1000ULL;
	const ULONGLONG device_ms = argc > 2 ? atoi(argv[2]) : 1000;
	const UINT_PTR shot_ms = argc > 3 ? atoi(argv[3]) : 0;
	const bool reload = argc > 4 && atoi(argv[4]) != 0;

	WNDCLASSW window_class = {};
	window_class.lpfnWndProc = &DefWindowProcW;
	window_class.hInstance = GetModuleHandleW(nullptr);
	window_class.lpszClassName = L"FFXIVGAME";
	RegisterClassW(&window_class);
	// Hidden, so testing doesn't put a window in the way; the add-on's
	// window still centers on where it is.
	const HWND game = CreateWindowW(L"FFXIVGAME", L"stand-in game", WS_OVERLAPPEDWINDOW, 200, 150, 1280, 720,
		nullptr, nullptr, window_class.hInstance, nullptr);

	wchar_t exe[MAX_PATH * 4];
	GetModuleFileNameW(nullptr, exe, MAX_PATH * 4);
	std::wstring dir = exe;
	dir.erase(dir.find_last_of(L'\\') + 1);

	// As ReShade loads and unloads its add-ons.
	const HMODULE reshade = LoadLibraryW((dir + L"fake_reshade.dll").c_str());
	const std::wstring addon_path = dir + L"lzshade.addon64";
	const auto load_addon = [&]() -> HMODULE {
		const HMODULE addon = LoadLibraryExW(addon_path.c_str(), nullptr,
			LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
		if (addon == nullptr)
			return nullptr;
		const auto addon_init = reinterpret_cast<bool (*)(HMODULE, HMODULE)>(GetProcAddress(addon, "AddonInit"));
		if (addon_init == nullptr || !addon_init(addon, reshade))
		{
			FreeLibrary(addon);
			return nullptr;
		}
		return addon;
	};
	const auto unload_addon = [&](HMODULE addon) {
		const auto addon_uninit = reinterpret_cast<void (*)(HMODULE, HMODULE)>(GetProcAddress(addon, "AddonUninit"));
		if (addon_uninit != nullptr)
			addon_uninit(addon, reshade);
		FreeLibrary(addon);
	};
	HMODULE addon = reshade != nullptr ? load_addon() : nullptr;
	if (addon != nullptr && reload)
	{
		pump();
		unload_addon(addon);
		printf("[host  %5llu ms] released the throwaway device\n", GetTickCount64() - g_start);
		addon = load_addon();
	}
	if (reshade == nullptr || addon == nullptr)
	{
		printf("[host] loading failed: %lu\n", GetLastError());
		return 1;
	}
	const auto init = reinterpret_cast<void (*)(reshade::api::effect_runtime *)>(GetProcAddress(reshade, "FakeInitRuntime"));
	const auto frame = reinterpret_cast<void (*)(reshade::api::effect_runtime *)>(GetProcAddress(reshade, "FakeFrame"));
	if (shot_ms != 0)
		CloseHandle(CreateThread(nullptr, 0, &shooter, reinterpret_cast<LPVOID>(shot_ms), 0, nullptr));

	const ULONGLONG loaded = GetTickCount64();
	while (GetTickCount64() - loaded < device_ms)
	{
		pump();
		Sleep(16);
	}

	fake_runtime runtime;
	runtime.hwnd = game;
	const ULONGLONG held = GetTickCount64();
	init(&runtime);
	printf("[host  %5llu ms] the game was held %llu ms\n", GetTickCount64() - g_start, GetTickCount64() - held);

	// A window resize recreates the runtime; that must not hold again.
	const ULONGLONG again = GetTickCount64();
	init(&runtime);
	printf("[host  %5llu ms] second runtime set-up took %llu ms\n", GetTickCount64() - g_start, GetTickCount64() - again);

	const ULONGLONG frames_start = GetTickCount64();
	ULONGLONG longest = 0, frames = 0;
	while (GetTickCount64() - frames_start < run_ms)
	{
		const ULONGLONG frame_start = GetTickCount64();
		pump();
		frame(&runtime);
		longest = std::max(longest, GetTickCount64() - frame_start);
		++frames;
		Sleep(16);
	}
	printf("[host  %5llu ms] %llu frames, longest %llu ms\n", GetTickCount64() - g_start, frames, longest);
	unload_addon(addon);
	return 0;
}
