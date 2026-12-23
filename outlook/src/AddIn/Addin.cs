// Le point d'entrée chargé par Outlook. Au démarrage : garder l'objet Outlook, rien d'autre (un complément lent
// est désactivé). Aucune exception ne doit remonter dans Outlook : chaque porte l'attrape et la note.
using System;
using System.IO;
using System.Runtime.InteropServices;
using Arcmail.Outlook.Core;

namespace Arcmail.Outlook
{
    [ComVisible(true), Guid("7C1E6B52-3D4A-4F0B-9E2D-A8C54B1F6E30"), ProgId("Arcmail.Outlook")]
    [ClassInterface(ClassInterfaceType.AutoDispatch)]
    public sealed class Addin : IDTExtensibility2, IRibbonExtensibility
    {
        private static readonly string Data = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Arcmail", "Outlook");
        private static readonly Log Journal = new Log(Path.Combine(Data, "arcmail.log"));

        private object? _application;
        private ArchiveWindow? _window;
        private SearchController? _search;
        private dynamic? _ribbon;
        private object? _quit, _closing;

        private void Safe(string where, Action action)
        {
            try { action(); }
            catch (Exception e) { Journal.Write(where, e); }
        }

        public void OnConnection(object application, int connectMode, object addInInst, ref Array custom) => _application = application;

        public void OnDisconnection(int removeMode, ref Array custom) => Safe("déchargement", Close);

        public void OnAddInsUpdate(ref Array custom) { }

        public void OnStartupComplete(ref Array custom) => Safe("démarrage", () =>
        {
            if (_application == null) return;
            _quit = Events.Listen(_application, typeof(IApplicationQuit), new QuitSink(() => Safe("fermeture", Close)), Journal);
            // La dernière fenêtre d'Outlook qui se ferme : le modèle objet répond encore, contrairement à plus tard.
            dynamic explorer = ((dynamic)_application).ActiveExplorer();
            if (explorer != null)
                _closing = Events.Listen((object)explorer, typeof(IExplorerClose), new CloseSink(() => Safe("dernière fenêtre", () =>
                {
                    if (_application != null && (int)((dynamic)_application).Explorers.Count <= 1) Close();
                })), Journal);
            // Ce qu'un arrêt brutal a laissé, une fois Outlook prêt.
            var later = new System.Windows.Forms.Timer { Interval = 3000 };
            later.Tick += (s, e) =>
            {
                later.Dispose();
                Safe("reprise", () => Search()?.Recover());
            };
            later.Start();
        });

        public void OnBeginShutdown(ref Array custom) => Safe("fermeture", Close);

        /// <summary>Sans effet s'il n'y a plus rien à fermer : plusieurs évènements y mènent.</summary>
        private void Close()
        {
            _window?.Shutdown();
            _window = null;
            _search?.Close();
        }

        private SearchController? Search()
        {
            if (_application == null) return null;
            return _search ??= new SearchController(_application, Data, Journal,
                () => Safe("état du ruban", () =>
                {
                    _ribbon?.InvalidateControl("arcmailStatus");
                    _ribbon?.InvalidateControl("arcmailClient");
                    _ribbon?.InvalidateControl("arcmailMore");
                }));
        }

        public string GetCustomUI(string ribbonId)
        {
            try
            {
                if (ribbonId != "Microsoft.Outlook.Explorer") return "";
                using (var stream = typeof(Addin).Assembly.GetManifestResourceStream("Ribbon.xml")!)
                using (var reader = new StreamReader(stream))
                    return reader.ReadToEnd();
            }
            catch (Exception e)
            {
                Journal.Write("ruban", e);
                return "";
            }
        }

        // Les gestes du ruban. `control` est un IRibbonControl, inutile ici.
        public void OnRibbonLoad(object ribbon) => _ribbon = ribbon;

        public string GetStatus(object control) => _search?.Status ?? " ";

        public void OnQuickSearch(object control, string text) => Safe("recherche", () => Search()?.Quick(text));

        // La liste « Client », montrée seulement s'il y en a plusieurs.
        public bool GetClientVisible(object control) => (_search?.Clients.Length ?? 0) > 1;

        public int GetClientCount(object control) => _search?.Clients.Length ?? 0;

        public string GetClientName(object control, int index) =>
            _search != null && index < _search.Clients.Length ? _search.Clients[index].Name : "";

        public int GetClientIndex(object control) => _search?.ClientIndex ?? 0;

        public void OnClient(object control, string id, int index) => Safe("client", () => _search?.Select(index));

        public void OnAdvanced(object control) => Safe("recherche avancée", () => Search()?.Advanced());

        public void OnMore(object control) => Safe("page suivante", () => Search()?.More());

        public bool GetCanShowMore(object control) => _search?.CanShowMore ?? false;

        public object? GetLogo(object control)
        {
            try { return Branding.RibbonImage(); }
            catch (Exception e)
            {
                Journal.Write("logo du ruban", e);
                return null;
            }
        }

        public void OnRestore(object control) => Safe("remise", () => Search()?.Restore());

        public void OnSettings(object control) => Safe("réglages", () =>
        {
            if (!SettingsDialog.Ask()) return;
            _search?.Reset();
            _window?.Reload();
        });

        public void OnBrowse(object control) => Safe("parcourir", () =>
        {
            if (_application == null) return;
            // Premier lancement : l'adresse du serveur, avant la fenêtre.
            if (Config.Server().Address == null && !SettingsDialog.Ask()) return;
            if (_window == null || _window.IsDisposed) _window = new ArchiveWindow(_application, Data, Journal);
            _window.Open("browse", null);
        });
    }
}
