// reshade.hpp includes <Windows.h>; mingw-w64 only ships the lowercase name.
// include_next looks only in the folders after this one: where file names
// ignore case (Windows, macOS), mingw's own <windows.h> finds this file too,
// and a plain #include would then include nothing.
#include_next <windows.h>
