/* Outlook tourne-t-il ? Appelé par les fenêtres d'installation seulement. Pose la propriété OUTLOOKRUNNING ;
 * ne ferme rien, et n'échoue jamais : au pire on ne sait pas, et l'installation continue. */
#include <windows.h>
#include <msi.h>
#include <msiquery.h>
#include <tlhelp32.h>

__declspec(dllexport) UINT __stdcall FindOutlook(MSIHANDLE install)
{
    const wchar_t *found = L"";
    HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snapshot != INVALID_HANDLE_VALUE) {
        PROCESSENTRY32W process;
        DWORD mine = 0, theirs = 0;
        process.dwSize = sizeof process;
        ProcessIdToSessionId(GetCurrentProcessId(), &mine);
        if (Process32FirstW(snapshot, &process)) {
            do {
                if (lstrcmpiW(process.szExeFile, L"OUTLOOK.EXE") == 0
                    /* Sur un serveur de bureau à distance, l'Outlook d'un collègue ne nous regarde pas. */
                    && ProcessIdToSessionId(process.th32ProcessID, &theirs) && theirs == mine) {
                    found = L"1";
                    break;
                }
            } while (Process32NextW(snapshot, &process));
        }
        CloseHandle(snapshot);
    }
    MsiSetPropertyW(install, L"OUTLOOKRUNNING", found);
    return ERROR_SUCCESS;
}
