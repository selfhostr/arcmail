// La préparation de WebView2, pour la connexion et pour « Parcourir ».
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using Arcmail.Outlook.Core;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

namespace Arcmail.Outlook
{
    internal static class WebViewHost
    {
        public const string RuntimeMissing =
            "Il manque « Microsoft Edge WebView2 Runtime » sur cet ordinateur.\n"
            + "Demandez à votre administrateur de l’installer (microsoft.com/edge/webview2, « Evergreen Standalone Installer »), "
            + "puis relancez Outlook.";

        private static bool _loaderSet;

        /// <summary>Faux si le moteur d'Edge manque.</summary>
        public static bool Available(Log log)
        {
            if (!_loaderSet)
            {
                var arch = RuntimeInformation.ProcessArchitecture.ToString().ToLowerInvariant();
                var folder = Path.GetDirectoryName(typeof(WebViewHost).Assembly.Location)!;
                // Un autre complément a pu charger WebView2 avant : le sien sert alors aussi.
                try { CoreWebView2Environment.SetLoaderDllFolderPath(Path.Combine(folder, "runtimes", "win-" + arch, "native")); }
                catch (Exception e) { log.Write("chargeur WebView2", e); }
                _loaderSet = true;
            }
            try
            {
                CoreWebView2Environment.GetAvailableBrowserVersionString();
                return true;
            }
            catch (WebView2RuntimeNotFoundException)
            {
                return false;
            }
        }

        public static async Task Prepare(WebView2 web, string data)
        {
            // Le dossier par défaut serait à côté d'outlook.exe, où l'on n'écrit pas.
            var environment = await CoreWebView2Environment.CreateAsync(null, Path.Combine(data, "WebView2"));
            await web.EnsureCoreWebView2Async(environment);
            var settings = web.CoreWebView2.Settings;
            settings.AreDevToolsEnabled = false;
            settings.AreHostObjectsAllowed = false;
            settings.IsPasswordAutosaveEnabled = false;
            settings.IsGeneralAutofillEnabled = false;
        }
    }
}
