// lzshade's ReShade add-on: updates lzshade, the shaders and ReShade as the
// game starts, before ReShade loads any shaders.
//
// ReShade loads this from the game folder whichever launcher started the
// game, as the game creates its Direct3D device. If `[LZSHADE] AutoUpdate` in
// ReShade.ini is on, it starts lzshade, named by `[LZSHADE] Command`, in the
// background: on Windows the Windows lzshade, and under Wine on Linux the
// Linux one (Wine can start Linux programs).
//
// ReShade loads shaders on the first frame after it sets up its effect
// runtime, which it announces with init_effect_runtime. The add-on holds that
// call until lzshade is done, so nothing reads the shader folders while
// lzshade replaces them and the shaders ReShade loads are the updated ones.
// The game draws nothing meanwhile, so a small window of the add-on's own
// shows the progress; the result shows in the corner of the game afterwards.
// A check that takes too long (a slow network) stops holding the game, and
// lzshade then leaves installing to the next start.
//
// On Windows lzshade talks to the add-on through pipes on its stdin and
// stdout. Under Wine it uses a loopback socket instead: Wine gives a Linux
// program started from a process without a console, like the game,
// /dev/null for stdin and stdout. Either closing says lzshade is done.
//
// Built by crates/core/build.rs with mingw-w64 and embedded in lzshade.

// First: winsock2.h has to come before windows.h, and ReShade's headers use
// __uuidof, which mingw declares in windows.h.
#include <winsock2.h>
#include <windows.h>

#define ImTextureID ImU64
#include <imgui.h>
#include <reshade.hpp>

#include <atomic>
#include <memory>
#include <string>
#include <vector>

// ReShade reads these exports for the Add-ons tab.
extern "C"
{
	__declspec(dllexport) const char *NAME = "lzshade";
	__declspec(dllexport) const char *DESCRIPTION =
		"Updates ReShade and the shaders through lzshade each time the game starts.";
}

namespace
{
	constexpr const char *SECTION = "LZSHADE";
	// Lines lzshade sends for the add-on rather than for people.
	constexpr const char *CONTROL = "@lzshade:";

	// How long lzshade has to connect back before it's taken as not running.
	constexpr long CONNECT_LIMIT_S = 15;
	// How long after the add-on loads the game is held for lzshade's check;
	// past that ReShade carries on and anything new goes in at the next start.
	constexpr ULONGLONG CHECK_LIMIT_MS = 10 * 1000;
	// How long the game is held while lzshade installs. Everything comes out
	// of lzshade's cache, so this takes seconds; it's only a backstop.
	constexpr ULONGLONG INSTALL_LIMIT_MS = 5 * 60 * 1000;
	// A check that takes longer than this gets the progress window too.
	constexpr ULONGLONG SLOW_CHECK_MS = 1000;
	// How long a finished update's result stays in the corner of the game.
	constexpr ULONGLONG RESULT_SHOWN_MS = 8 * 1000;
	constexpr ULONGLONG ERROR_SHOWN_MS = 15 * 1000;
	// The longest line from lzshade that's kept; the rest of a longer one is
	// dropped, so a hook printing without newlines can't use up memory.
	constexpr size_t LINE_LIMIT = 16 * 1024;

	HMODULE g_module = nullptr;
	bool g_auto_update = true;

	// Where the update is. The worker moves it from checking to installing
	// when lzshade asks to change files; the render thread moves it from
	// checking to released when it stops waiting. Whichever comes first wins,
	// so lzshade never changes files ReShade may be loading.
	enum class phase : int
	{
		checking,
		installing,
		released,
	};
	std::atomic<phase> g_phase = phase::checking;
	// Whether this load of the add-on has started its update.
	bool g_update_started = false;
	// Set once the worker is done, lzshade's work and all.
	HANDLE g_finished = nullptr;
	ULONGLONG g_started = 0;
	// Whether ReShade's first shader load has been held already.
	std::atomic<bool> g_held = false;

	// What the windows and the Add-ons tab show; written by the worker.
	SRWLOCK g_ui_lock = SRWLOCK_INIT;
	std::string g_status = "Not run yet.";
	// The progress window, while the game is held.
	std::string g_progress_title = "lzshade";
	std::string g_progress_detail = "Checking for updates...";
	// 0 to 1, or below 0 for a bar that just moves.
	float g_progress = -1.0f;
	// The result in the corner of the game. Its time on screen starts at
	// the first frame that shows it.
	std::string g_result_title, g_result_text;
	ULONGLONG g_result_shown_ms = 0;
	ULONGLONG g_result_until = 0;

	struct progress_state
	{
		std::string title, detail;
		float progress;
	};

	void set_status(const std::string &status)
	{
		AcquireSRWLockExclusive(&g_ui_lock);
		g_status = status;
		ReleaseSRWLockExclusive(&g_ui_lock);
	}

	std::string get_status()
	{
		AcquireSRWLockShared(&g_ui_lock);
		std::string status = g_status;
		ReleaseSRWLockShared(&g_ui_lock);
		return status;
	}

	void set_progress(const std::string &title, const std::string &detail)
	{
		AcquireSRWLockExclusive(&g_ui_lock);
		g_progress_title = title;
		g_progress_detail = detail;
		g_progress = -1.0f;
		ReleaseSRWLockExclusive(&g_ui_lock);
	}

	void set_progress_detail(const std::string &detail)
	{
		AcquireSRWLockExclusive(&g_ui_lock);
		g_progress_detail = detail;
		g_progress = -1.0f;
		ReleaseSRWLockExclusive(&g_ui_lock);
	}

	void set_progress_value(float progress)
	{
		AcquireSRWLockExclusive(&g_ui_lock);
		g_progress = progress;
		ReleaseSRWLockExclusive(&g_ui_lock);
	}

	progress_state get_progress()
	{
		AcquireSRWLockShared(&g_ui_lock);
		progress_state state = { g_progress_title, g_progress_detail, g_progress };
		ReleaseSRWLockShared(&g_ui_lock);
		return state;
	}

	void show_result(const std::string &title, const std::string &text, ULONGLONG shown_ms)
	{
		AcquireSRWLockExclusive(&g_ui_lock);
		g_result_title = title;
		g_result_text = text;
		g_result_shown_ms = shown_ms;
		g_result_until = 0;
		ReleaseSRWLockExclusive(&g_ui_lock);
	}

	// The result to draw this frame, if any; starts its time on screen.
	bool take_result(std::string &title, std::string &text)
	{
		AcquireSRWLockExclusive(&g_ui_lock);
		const ULONGLONG now = GetTickCount64();
		if (g_result_shown_ms != 0 && g_result_until == 0)
			g_result_until = now + g_result_shown_ms;
		const bool visible = now < g_result_until;
		if (visible)
		{
			title = g_result_title;
			text = g_result_text;
		}
		ReleaseSRWLockExclusive(&g_ui_lock);
		return visible;
	}

	bool starts_with(const std::string &text, const char *prefix)
	{
		return text.rfind(prefix, 0) == 0;
	}

	void log(reshade::log::level level, const std::string &message)
	{
		reshade::log::message(level, ("lzshade: " + message).c_str());
	}

	std::wstring widen(const std::string &text)
	{
		if (text.empty())
			return {};
		const int size = MultiByteToWideChar(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), nullptr, 0);
		std::wstring wide(size, L'\0');
		MultiByteToWideChar(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), wide.data(), size);
		return wide;
	}

	// Wine's exports for converting between Windows and Linux paths. They
	// return memory from the process heap.
	using unix_name_fn = char *(__cdecl *)(const WCHAR *);
	using dos_name_fn = WCHAR *(__cdecl *)(const char *);

	std::string to_unix(unix_name_fn convert, const std::wstring &path)
	{
		char *name = convert(path.c_str());
		if (name == nullptr)
			return {};
		std::string result = name;
		HeapFree(GetProcessHeap(), 0, name);
		return result;
	}

	std::wstring to_dos(dos_name_fn convert, const std::string &path)
	{
		WCHAR *name = convert(path.c_str());
		if (name == nullptr)
			return {};
		std::wstring result = name;
		HeapFree(GetProcessHeap(), 0, name);
		return result;
	}

	void strip_suffix(std::string &text, const std::string &suffix)
	{
		if (text.size() >= suffix.size() && text.compare(text.size() - suffix.size(), suffix.size(), suffix) == 0)
			text.erase(text.size() - suffix.size());
	}

	// The folder this add-on (and so ReShade and the game) is in.
	std::wstring module_dir()
	{
		WCHAR path[MAX_PATH * 4] = {};
		const DWORD length = GetModuleFileNameW(g_module, path, ARRAYSIZE(path));
		if (length == 0 || length >= ARRAYSIZE(path))
			return {};
		std::wstring dir = path;
		const size_t separator = dir.find_last_of(L"\\/");
		if (separator == std::wstring::npos)
			return {};
		dir.erase(separator);
		return dir;
	}

	// The Wine prefix the game runs in, worked out from where C: points.
	std::string prefix(unix_name_fn convert)
	{
		std::string drive_c = to_unix(convert, L"C:\\");
		while (!drive_c.empty() && drive_c.back() == '/')
			drive_c.pop_back();
		strip_suffix(drive_c, "/dosdevices/c:");
		strip_suffix(drive_c, "/drive_c");
		return drive_c;
	}

	// One argument for a command line, quoted the way CommandLineToArgvW (and
	// Wine, starting a Linux program) splits it again: backslashes are only
	// special before a quote, so those, and any at the end, are doubled.
	std::wstring quote(const std::wstring &arg)
	{
		std::wstring quoted = L"\"";
		size_t backslashes = 0;
		for (const wchar_t c : arg)
		{
			if (c == L'\\')
			{
				++backslashes;
				continue;
			}
			quoted.append(c == L'"' ? backslashes * 2 + 1 : backslashes, L'\\');
			backslashes = 0;
			quoted += c;
		}
		quoted.append(backslashes * 2, L'\\');
		quoted += L'"';
		return quoted;
	}

	// How lzshade's output reaches the add-on and the add-on's answers reach
	// lzshade: a pipe on Windows, a loopback socket under Wine.
	struct channel
	{
		virtual ~channel() = default;
		// Up to `size` bytes into `buffer`; 0 once lzshade is done.
		virtual int receive(char *buffer, int size) = 0;
		virtual void send(const char *text, int size) = 0;
	};

	struct socket_channel : channel
	{
		SOCKET connection;
		explicit socket_channel(SOCKET connection) : connection(connection) {}
		int receive(char *buffer, int size) override
		{
			const int received = recv(connection, buffer, size, 0);
			return received > 0 ? received : 0;
		}
		void send(const char *text, int size) override { ::send(connection, text, size, 0); }
	};

	struct pipe_channel : channel
	{
		HANDLE from_lzshade, to_lzshade;
		pipe_channel(HANDLE from_lzshade, HANDLE to_lzshade) : from_lzshade(from_lzshade), to_lzshade(to_lzshade) {}
		int receive(char *buffer, int size) override
		{
			DWORD received = 0;
			return ReadFile(from_lzshade, buffer, static_cast<DWORD>(size), &received, nullptr) ? static_cast<int>(received) : 0;
		}
		void send(const char *text, int size) override
		{
			DWORD written = 0;
			WriteFile(to_lzshade, text, static_cast<DWORD>(size), &written, nullptr);
		}
	};

	// Handles one line from lzshade. Returns false for control lines.
	bool handle_line(channel &lzshade, const std::string &line)
	{
		if (!starts_with(line, CONTROL))
		{
			log(reshade::log::level::info, line);
			if (g_phase == phase::installing && starts_with(line, "==> "))
				set_progress_detail(line.substr(4));
			return true;
		}

		const std::string control = line.substr(std::char_traits<char>::length(CONTROL));
		if (control == "install")
		{
			// Only while ReShade is still held back from loading shaders.
			phase expected = phase::checking;
			const bool go = g_phase.compare_exchange_strong(expected, phase::installing);
			if (go)
				set_progress("lzshade: updating", "Starting...");
			else
				log(reshade::log::level::warning, "ReShade is already loading shaders; leaving the update for the next start");
			lzshade.send(go ? "go\n" : "later\n", go ? 3 : 6);
		}
		else if (starts_with(control, "progress "))
		{
			unsigned long long done = 0, total = 0;
			if (sscanf(control.c_str() + 9, "%llu %llu", &done, &total) == 2 && total != 0)
				set_progress_value(static_cast<float>(done) / static_cast<float>(total));
		}
		return false;
	}

	// Handles what lzshade sends until it's done. Returns the last line for
	// people, which is lzshade's result.
	std::string read_lines(channel &lzshade)
	{
		std::string pending, last_line;
		// Dropping the rest of a line longer than LINE_LIMIT.
		bool overlong = false;
		const auto take = [&](std::string line) {
			if (!line.empty() && line.back() == '\r')
				line.pop_back();
			if (!line.empty() && handle_line(lzshade, line))
				last_line = std::move(line);
		};
		char buffer[4096];
		int received = 0;
		while ((received = lzshade.receive(buffer, sizeof(buffer))) > 0)
		{
			pending.append(buffer, received);
			for (size_t end; (end = pending.find('\n')) != std::string::npos; pending.erase(0, end + 1))
			{
				if (overlong)
					overlong = false;
				else
					take(pending.substr(0, end));
			}
			if (pending.size() > LINE_LIMIT)
			{
				if (!overlong)
					take(pending.substr(0, LINE_LIMIT));
				overlong = true;
				pending.clear();
			}
		}
		if (!pending.empty() && !overlong)
			take(pending);
		return last_line;
	}

	// Shows how the update went. `crash` says why lzshade stopped without
	// giving a result of its own, if it did.
	void report(std::string last_line, const std::string &crash)
	{
		if (!crash.empty() && !starts_with(last_line, "Update failed"))
			last_line = "Update failed: " + crash;

		set_status(last_line.empty() ? "Done." : last_line);
		if (starts_with(last_line, "Update failed"))
			show_result("lzshade: update failed", last_line.substr(std::min<size_t>(last_line.size(), 15)), ERROR_SHOWN_MS);
		else if (!last_line.empty() && last_line != "Everything is up to date.")
			show_result(g_phase == phase::installing ? "lzshade: updated" : "lzshade", last_line, RESULT_SHOWN_MS);
	}

	void could_not_start(const std::string &command, const std::string &why)
	{
		set_status("Couldn't start " + command + "; run `lzshade install` again.");
		log(reshade::log::level::error, "couldn't start " + command + " (" + why + ")");
	}

	// Under Wine: a Linux lzshade gets nothing on stdin and stdout when the
	// game starts it, so the add-on listens on a free loopback port, starts
	// lzshade pointed at it, and handles what it sends until it closes the
	// connection.
	void run_under_wine(const std::string &command)
	{
		const HMODULE kernel32 = GetModuleHandleW(L"kernel32.dll");
		const auto unix_name = reinterpret_cast<unix_name_fn>(GetProcAddress(kernel32, "wine_get_unix_file_name"));
		const auto dos_name = reinterpret_cast<dos_name_fn>(GetProcAddress(kernel32, "wine_get_dos_file_name"));
		if (unix_name == nullptr || dos_name == nullptr)
		{
			set_status("ReShade.ini names a Linux lzshade, but the game isn't running under Wine.");
			log(reshade::log::level::warning, "[LZSHADE] Command is a Linux path, but this isn't Wine; skipping the update");
			return;
		}
		const std::string game = to_unix(unix_name, module_dir());
		const std::string pfx = prefix(unix_name);
		const std::wstring exe = to_dos(dos_name, command);
		if (game.empty() || pfx.empty() || exe.empty())
		{
			set_status("Couldn't work out the game or Wine prefix folders.");
			log(reshade::log::level::error, "couldn't work out the game folder, Wine prefix or lzshade path");
			return;
		}

		WSADATA wsa;
		if (WSAStartup(MAKEWORD(2, 2), &wsa) != 0)
		{
			set_status("Couldn't start lzshade: no network sockets.");
			return;
		}
		const SOCKET listener = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
		sockaddr_in address = {};
		address.sin_family = AF_INET;
		address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
		int length = sizeof(address);
		if (listener == INVALID_SOCKET ||
			bind(listener, reinterpret_cast<sockaddr *>(&address), sizeof(address)) != 0 ||
			listen(listener, 1) != 0 ||
			getsockname(listener, reinterpret_cast<sockaddr *>(&address), &length) != 0)
		{
			if (listener != INVALID_SOCKET)
				closesocket(listener);
			set_status("Couldn't start lzshade: no loopback socket.");
			log(reshade::log::level::error, "couldn't open a loopback socket (error " + std::to_string(WSAGetLastError()) + ")");
			WSACleanup();
			return;
		}

		std::wstring command_line = quote(exe) +
			L" update --on-launch --report-to 127.0.0.1:" + std::to_wstring(ntohs(address.sin_port)) +
			L" --game-path " + quote(widen(game)) +
			L" --prefix " + quote(widen(pfx));

		set_status("Checking for updates...");
		log(reshade::log::level::info, "running " + command + " update --on-launch");
		STARTUPINFOW startup = { sizeof(startup) };
		PROCESS_INFORMATION process = {};
		if (!CreateProcessW(exe.c_str(), command_line.data(), nullptr, nullptr, FALSE, 0, nullptr, nullptr, &startup, &process))
		{
			closesocket(listener);
			could_not_start(command, "error " + std::to_string(GetLastError()));
			WSACleanup();
			return;
		}
		// Wine hands back no handles for a Linux program, but close any.
		if (process.hProcess != nullptr)
			CloseHandle(process.hProcess);
		if (process.hThread != nullptr)
			CloseHandle(process.hThread);

		fd_set ready;
		FD_ZERO(&ready);
		FD_SET(listener, &ready);
		timeval limit = { CONNECT_LIMIT_S, 0 };
		const SOCKET connection = select(0, &ready, nullptr, nullptr, &limit) == 1 ? accept(listener, nullptr, nullptr) : INVALID_SOCKET;
		closesocket(listener);
		if (connection == INVALID_SOCKET)
		{
			set_status(command + " didn't respond; run `lzshade install` again.");
			log(reshade::log::level::error, command + " didn't connect back; is it still there?");
			WSACleanup();
			return;
		}
		socket_channel lzshade(connection);
		// lzshade under Wine reports a crash on the connection itself.
		report(read_lines(lzshade), {});
		closesocket(connection);
		WSACleanup();
	}

	// On Windows (or a Windows lzshade under Wine): lzshade runs with pipes
	// for stdin and stdout, without a console window, and inherits only those.
	void run_native(const std::string &command)
	{
		const std::wstring exe = widen(command);
		// A relative name would be looked for in the game's working folder.
		const bool absolute = (exe.size() >= 3 && exe[1] == L':' && (exe[2] == L'\\' || exe[2] == L'/')) ||
			exe.rfind(L"\\\\", 0) == 0;
		if (!absolute)
		{
			set_status("[LZSHADE] Command in ReShade.ini isn't a full path; run `lzshade install` again.");
			log(reshade::log::level::error, "[LZSHADE] Command isn't an absolute path; skipping the update");
			return;
		}
		const std::wstring game = module_dir();
		if (game.empty())
		{
			set_status("Couldn't work out the game folder.");
			return;
		}

		SECURITY_ATTRIBUTES inheritable = { sizeof(inheritable), nullptr, TRUE };
		HANDLE from_lzshade = nullptr, lzshade_stdout = nullptr, lzshade_stdin = nullptr, to_lzshade = nullptr;
		if (!CreatePipe(&from_lzshade, &lzshade_stdout, &inheritable, 0))
		{
			could_not_start(command, "no pipe, error " + std::to_string(GetLastError()));
			return;
		}
		if (!CreatePipe(&lzshade_stdin, &to_lzshade, &inheritable, 0))
		{
			CloseHandle(from_lzshade);
			CloseHandle(lzshade_stdout);
			could_not_start(command, "no pipe, error " + std::to_string(GetLastError()));
			return;
		}
		// The add-on's own ends stay here.
		SetHandleInformation(from_lzshade, HANDLE_FLAG_INHERIT, 0);
		SetHandleInformation(to_lzshade, HANDLE_FLAG_INHERIT, 0);

		// Hand lzshade its two pipe ends and nothing else the game has open.
		HANDLE inherited[] = { lzshade_stdin, lzshade_stdout };
		SIZE_T list_size = 0;
		InitializeProcThreadAttributeList(nullptr, 1, 0, &list_size);
		// Pointer-aligned storage for the list.
		std::vector<ULONG_PTR> list_storage(list_size / sizeof(ULONG_PTR) + 1);
		auto list = reinterpret_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(list_storage.data());
		const bool initialized = list_size != 0 && InitializeProcThreadAttributeList(list, 1, 0, &list_size);
		const bool limited = initialized &&
			UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, inherited, sizeof(inherited), nullptr, nullptr);

		STARTUPINFOEXW startup = {};
		startup.StartupInfo.cb = limited ? sizeof(startup) : sizeof(startup.StartupInfo);
		startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
		startup.StartupInfo.hStdInput = lzshade_stdin;
		startup.StartupInfo.hStdOutput = lzshade_stdout;
		startup.StartupInfo.hStdError = lzshade_stdout;
		startup.lpAttributeList = limited ? list : nullptr;

		std::wstring command_line = quote(exe) + L" update --on-launch --game-path " + quote(game);
		set_status("Checking for updates...");
		log(reshade::log::level::info, "running " + command + " update --on-launch");
		PROCESS_INFORMATION process = {};
		const DWORD flags = CREATE_NO_WINDOW | (limited ? EXTENDED_STARTUPINFO_PRESENT : 0);
		const BOOL started = CreateProcessW(exe.c_str(), command_line.data(), nullptr, nullptr, TRUE, flags, nullptr, nullptr, &startup.StartupInfo, &process);
		const DWORD error = GetLastError();
		if (initialized)
			DeleteProcThreadAttributeList(list);
		// lzshade has its own copies now; ours would keep the pipe open.
		CloseHandle(lzshade_stdin);
		CloseHandle(lzshade_stdout);
		if (!started)
		{
			CloseHandle(from_lzshade);
			CloseHandle(to_lzshade);
			could_not_start(command, "error " + std::to_string(error));
			return;
		}
		CloseHandle(process.hThread);

		pipe_channel lzshade(from_lzshade, to_lzshade);
		const std::string last_line = read_lines(lzshade);
		CloseHandle(to_lzshade);
		CloseHandle(from_lzshade);

		// lzshade says why when it fails, and exits with 1. Any other failing
		// exit (a crash, or a command line it didn't understand) said nothing
		// useful, so its last line mustn't pass for a result.
		std::string crash;
		DWORD exit_code = 0;
		if (WaitForSingleObject(process.hProcess, 5000) == WAIT_OBJECT_0 &&
			GetExitCodeProcess(process.hProcess, &exit_code) && exit_code != 0 && exit_code != 1)
		{
			char code[16];
			snprintf(code, sizeof(code), "0x%lX", static_cast<unsigned long>(exit_code));
			crash = std::string("lzshade stopped unexpectedly (exit code ") + code + ")";
		}
		CloseHandle(process.hProcess);
		report(last_line, crash);
	}

	// A Linux path (as lzshade on Linux writes it) means the Linux lzshade,
	// run through Wine; anything else is a Windows program.
	void run_update(const std::string &command)
	{
		if (command[0] == '/')
			run_under_wine(command);
		else
			run_native(command);
	}

	// The worker thread's work: runs the update, then says it's done.
	void run_worker(std::string *param)
	{
		const std::unique_ptr<std::string> command(param);
		// An exception leaving this thread would end the game with it.
		try
		{
			run_update(*command);
		}
		catch (...)
		{
			try
			{
				set_status("The update stopped on an internal error.");
				log(reshade::log::level::error, "the update stopped on an internal error");
			}
			catch (...)
			{
			}
		}
		SetEvent(g_finished);
	}

	DWORD WINAPI update_thread(LPVOID param)
	{
		run_worker(static_cast<std::string *>(param));
		// Lets go of the reference start_update took for this thread as its
		// very last act, so the add-on can only be unloaded once none of its
		// code is running.
		FreeLibraryAndExitThread(g_module, 0);
	}

	void start_update()
	{
		reshade::get_config_value(nullptr, SECTION, "AutoUpdate", g_auto_update);
		if (!g_auto_update)
		{
			set_status("Off.");
			return;
		}

		char command[4096] = {};
		size_t size = sizeof(command);
		if (!reshade::get_config_value(nullptr, SECTION, "Command", command, &size) || command[0] == '\0')
		{
			set_status("ReShade.ini doesn't say where lzshade is; run `lzshade install` again.");
			log(reshade::log::level::warning, "no [LZSHADE] Command in ReShade.ini; skipping the update");
			return;
		}
		// A value that fills the whole buffer may have been cut short, and a
		// cut-off path could name some other program.
		if (strnlen(command, sizeof(command)) >= sizeof(command) - 1)
		{
			set_status("[LZSHADE] Command in ReShade.ini is too long.");
			log(reshade::log::level::error, "[LZSHADE] Command is too long; skipping the update");
			return;
		}

		g_finished = CreateEventW(nullptr, TRUE, FALSE, nullptr);
		if (g_finished == nullptr)
		{
			set_status("Couldn't start the update.");
			return;
		}
		g_started = GetTickCount64();
		// ReShade unloads its add-ons when the game releases its last device,
		// which some games do with a throwaway device before the real one.
		// The worker holds a reference of its own, so the add-on's code stays
		// loaded until the worker is done rather than being unloaded under
		// it. (Registration follows ReShade's loads and unloads on its own,
		// through AddonInit and AddonUninit.)
		HMODULE self = nullptr;
		if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, reinterpret_cast<LPCWSTR>(&g_module), &self))
		{
			set_status("Couldn't start the update.");
			SetEvent(g_finished);
			return;
		}
		auto owned = std::make_unique<std::string>(command);
		const HANDLE worker = CreateThread(nullptr, 0, &update_thread, owned.get(), 0, nullptr);
		if (worker == nullptr)
		{
			FreeLibrary(self);
			set_status("Couldn't start the update.");
			SetEvent(g_finished);
			return;
		}
		// The thread owns it now.
		owned.release();
		CloseHandle(worker);
	}

	// The progress window, drawn with plain GDI on a thread of its own: the
	// game's thread is the one being held, so it can't draw anything.
	namespace progress_window
	{
		constexpr const wchar_t *CLASS_NAME = L"lzshade_progress";
		constexpr int WIDTH = 460, HEIGHT = 104;
		constexpr UINT_PTR TIMER = 1;

		std::atomic<bool> g_show = false;
		std::atomic<bool> g_close = false;
		HFONT g_title_font = nullptr, g_text_font = nullptr;

		void fill(HDC dc, int left, int top, int right, int bottom, COLORREF color)
		{
			const RECT rect = { left, top, right, bottom };
			const HBRUSH brush = CreateSolidBrush(color);
			FillRect(dc, &rect, brush);
			DeleteObject(brush);
		}

		void text(HDC dc, const std::string &value, HFONT font, COLORREF color, int left, int top, int right, int bottom)
		{
			RECT rect = { left, top, right, bottom };
			const std::wstring wide = widen(value);
			SelectObject(dc, font);
			SetTextColor(dc, color);
			DrawTextW(dc, wide.c_str(), static_cast<int>(wide.size()), &rect, DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX | DT_VCENTER);
		}

		void paint(HWND window, HDC target)
		{
			RECT client;
			GetClientRect(window, &client);
			const int width = client.right, height = client.bottom;

			// Drawn off screen first, so it doesn't flicker.
			const HDC dc = CreateCompatibleDC(target);
			const HBITMAP bitmap = CreateCompatibleBitmap(target, width, height);
			const HGDIOBJ old_bitmap = SelectObject(dc, bitmap);
			const HGDIOBJ old_font = GetCurrentObject(dc, OBJ_FONT);

			fill(dc, 0, 0, width, height, RGB(70, 70, 78));
			fill(dc, 1, 1, width - 1, height - 1, RGB(28, 28, 32));
			SetBkMode(dc, TRANSPARENT);

			const progress_state state = get_progress();
			text(dc, state.title, g_title_font, RGB(236, 236, 242), 20, 14, width - 20, 40);
			text(dc, state.detail, g_text_font, RGB(160, 160, 172), 20, 42, width - 20, 64);

			const int left = 20, right = width - 20, top = height - 28, bottom = height - 20;
			fill(dc, left, top, right, bottom, RGB(58, 58, 66));
			const COLORREF bar = RGB(96, 150, 240);
			if (state.progress >= 0.0f)
			{
				const float done = state.progress > 1.0f ? 1.0f : state.progress;
				fill(dc, left, top, left + static_cast<int>((right - left) * done), bottom, bar);
			}
			else
			{
				// No percentage to show: a block sliding along the track.
				const int span = right - left, block = span / 4;
				const int offset = static_cast<int>(GetTickCount64() % 1500 * (span + block) / 1500) - block;
				fill(dc, left + (offset < 0 ? 0 : offset), top, left + (offset + block > span ? span : offset + block), bottom, bar);
			}

			BitBlt(target, 0, 0, width, height, dc, 0, 0, SRCCOPY);
			SelectObject(dc, old_font);
			SelectObject(dc, old_bitmap);
			DeleteObject(bitmap);
			DeleteDC(dc);
		}

		// Centered over the game's window, or the screen if it has none yet.
		void place(HWND window, HWND game)
		{
			RECT area = {};
			if (game == nullptr || !IsWindow(game) || !GetWindowRect(game, &area) || area.right - area.left < WIDTH)
			{
				MONITORINFO monitor = { sizeof(monitor) };
				GetMonitorInfoW(MonitorFromWindow(game, MONITOR_DEFAULTTOPRIMARY), &monitor);
				area = monitor.rcWork;
			}
			const int x = area.left + (area.right - area.left - WIDTH) / 2;
			const int y = area.top + (area.bottom - area.top - HEIGHT) / 2;
			SetWindowPos(window, HWND_TOPMOST, x, y, WIDTH, HEIGHT, SWP_NOACTIVATE);
		}

		LRESULT CALLBACK window_proc(HWND window, UINT message, WPARAM wparam, LPARAM lparam)
		{
			switch (message)
			{
			case WM_TIMER:
				if (g_close)
				{
					DestroyWindow(window);
					return 0;
				}
				if (g_show && !IsWindowVisible(window))
				{
					place(window, reinterpret_cast<HWND>(GetWindowLongPtrW(window, GWLP_USERDATA)));
					ShowWindow(window, SW_SHOWNOACTIVATE);
				}
				InvalidateRect(window, nullptr, FALSE);
				return 0;
			case WM_PAINT:
			{
				PAINTSTRUCT ps;
				const HDC dc = BeginPaint(window, &ps);
				paint(window, dc);
				EndPaint(window, &ps);
				return 0;
			}
			case WM_PRINTCLIENT:
				paint(window, reinterpret_cast<HDC>(wparam));
				return 0;
			case WM_ERASEBKGND:
				return 1;
			case WM_MOUSEACTIVATE:
				return MA_NOACTIVATE;
			case WM_DESTROY:
				PostQuitMessage(0);
				return 0;
			}
			return DefWindowProcW(window, message, wparam, lparam);
		}

		DWORD WINAPI thread(LPVOID game)
		{
			WNDCLASSEXW window_class = { sizeof(window_class) };
			window_class.lpfnWndProc = &window_proc;
			window_class.hInstance = g_module;
			window_class.hCursor = LoadCursorW(nullptr, IDC_ARROW);
			window_class.lpszClassName = CLASS_NAME;
			RegisterClassExW(&window_class); // Fails harmlessly if already registered.

			g_title_font = CreateFontW(-17, 0, 0, 0, FW_SEMIBOLD, FALSE, FALSE, FALSE, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
				CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_PITCH | FF_SWISS, L"Segoe UI");
			g_text_font = CreateFontW(-14, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
				CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_PITCH | FF_SWISS, L"Segoe UI");

			const HWND window = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
				CLASS_NAME, L"lzshade", WS_POPUP, 0, 0, WIDTH, HEIGHT, nullptr, nullptr, g_module, nullptr);
			if (window != nullptr)
			{
				SetWindowLongPtrW(window, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(game));
				SetTimer(window, TIMER, 33, nullptr);
				MSG message;
				while (GetMessageW(&message, nullptr, 0, 0) > 0)
				{
					TranslateMessage(&message);
					DispatchMessageW(&message);
				}
			}

			DeleteObject(g_title_font);
			DeleteObject(g_text_font);
			return 0;
		}

		// Starts the window hidden; `show` puts it up.
		HANDLE open(HWND game)
		{
			g_show = false;
			g_close = false;
			return CreateThread(nullptr, 0, &thread, game, 0, nullptr);
		}

		void show()
		{
			g_show = true;
		}

		void close(HANDLE window_thread)
		{
			if (window_thread == nullptr)
				return;
			g_close = true;
			WaitForSingleObject(window_thread, 1000);
			CloseHandle(window_thread);
		}
	}

	// On the game's render thread, before ReShade loads any shaders: waits
	// for lzshade, with the progress window up while it installs or if its
	// check is slow.
	void on_init_effect_runtime(reshade::api::effect_runtime *runtime)
	{
		if (g_finished == nullptr || g_held.exchange(true))
			return;
		if (WaitForSingleObject(g_finished, 0) == WAIT_OBJECT_0)
			return;

		const ULONGLONG held_at = GetTickCount64();
		const HANDLE window = progress_window::open(static_cast<HWND>(runtime->get_hwnd()));
		while (WaitForSingleObject(g_finished, 50) == WAIT_TIMEOUT)
		{
			const ULONGLONG now = GetTickCount64();
			const phase current = g_phase;
			if (current == phase::installing)
			{
				progress_window::show();
				if (now - held_at >= INSTALL_LIMIT_MS)
				{
					log(reshade::log::level::error, "lzshade is taking too long to install; loading shaders anyway");
					break;
				}
			}
			else if (current == phase::checking)
			{
				if (now - g_started >= CHECK_LIMIT_MS)
				{
					phase expected = phase::checking;
					if (g_phase.compare_exchange_strong(expected, phase::released))
					{
						log(reshade::log::level::warning, "lzshade's check is taking too long; loading shaders without waiting");
						break;
					}
					continue; // lzshade asked to install just now.
				}
				if (now - held_at >= SLOW_CHECK_MS)
					progress_window::show();
			}
		}
		progress_window::close(window);
		log(reshade::log::level::info, "held ReShade's shader loading for " + std::to_string(GetTickCount64() - held_at) + " ms");
	}

	// The result in the corner of the game, for a few seconds after it starts.
	void draw_result()
	{
		std::string title, text;
		if (!take_result(title, text))
			return;

		const ImVec2 display = ImGui::GetIO().DisplaySize;
		ImGui::SetNextWindowPos(ImVec2(display.x - 20.0f, 20.0f), ImGuiCond_Always, ImVec2(1.0f, 0.0f));
		ImGui::SetNextWindowBgAlpha(0.85f);
		const ImGuiWindowFlags flags = ImGuiWindowFlags_NoDecoration | ImGuiWindowFlags_AlwaysAutoResize |
			ImGuiWindowFlags_NoSavedSettings | ImGuiWindowFlags_NoFocusOnAppearing | ImGuiWindowFlags_NoNav |
			ImGuiWindowFlags_NoInputs;
		if (ImGui::Begin("lzshade##result", nullptr, flags))
		{
			ImGui::TextUnformatted(title.c_str(), nullptr);
			ImGui::TextDisabled("%s", text.c_str());
		}
		ImGui::End();
	}

	// Runs on the render thread every frame, overlay open or not.
	void on_overlay(reshade::api::effect_runtime *)
	{
		draw_result();
	}

	void draw_settings(reshade::api::effect_runtime *)
	{
		if (ImGui::Checkbox("Update ReShade and shaders when the game starts", &g_auto_update))
			reshade::set_config_value(nullptr, SECTION, "AutoUpdate", g_auto_update);
		ImGui::TextWrapped("Last run: %s", get_status().c_str());
		ImGui::TextDisabled("Takes effect the next time the game starts.");
	}
}

// ReShade calls AddonInit each time it loads its add-ons (as the game makes
// its first device) and AddonUninit each time it unloads them (after the
// game releases its last one). Registering here rather than in DllMain keeps
// the add-on registered exactly while ReShade has it loaded, even when the
// update worker keeps the DLL itself loaded across an unload.
extern "C" __declspec(dllexport) bool AddonInit(HMODULE addon_module, HMODULE reshade_module)
{
	if (!reshade::register_addon(addon_module, reshade_module))
		return false;
	reshade::register_overlay(nullptr, &draw_settings);
	reshade::register_event<reshade::addon_event::init_effect_runtime>(&on_init_effect_runtime);
	reshade::register_event<reshade::addon_event::reshade_overlay>(&on_overlay);
	// A reload while the worker still holds the DLL finds the update
	// already running.
	if (!g_update_started)
	{
		g_update_started = true;
		start_update();
	}
	return true;
}

extern "C" __declspec(dllexport) void AddonUninit(HMODULE addon_module, HMODULE reshade_module)
{
	reshade::unregister_event<reshade::addon_event::reshade_overlay>(&on_overlay);
	reshade::unregister_event<reshade::addon_event::init_effect_runtime>(&on_init_effect_runtime);
	reshade::unregister_overlay(nullptr, &draw_settings);
	reshade::unregister_addon(addon_module, reshade_module);
}

BOOL APIENTRY DllMain(HMODULE module, DWORD reason, LPVOID)
{
	if (reason == DLL_PROCESS_ATTACH)
		g_module = module;
	return TRUE;
}
