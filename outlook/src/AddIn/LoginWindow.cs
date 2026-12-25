// La connexion, et rien d'autre : la page du serveur (mot de passe, double authentification) dans une petite
// fenêtre. Dès que la session vaut, la fenêtre se ferme et le complément s'en sert. Le cookie reste en mémoire.
using System;
using System.Drawing;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;
using Arcmail.Outlook.Core;
using Microsoft.Web.WebView2.WinForms;

namespace Arcmail.Outlook
{
    internal sealed class Session : IDisposable
    {
        public Session(ArchiveApi api, Me me)
        {
            Api = api;
            Me = me;
        }

        public ArchiveApi Api { get; }
        public Me Me { get; }
        public void Dispose() => Api.Dispose();
    }

    internal sealed class LoginWindow : Form
    {
        private readonly TaskCompletionSource<Session?> _done = new TaskCompletionSource<Session?>();
        private readonly System.Windows.Forms.Timer _watch = new System.Windows.Forms.Timer { Interval = 700 };
        private readonly WebView2 _web = new WebView2 { Dock = DockStyle.Fill };
        private readonly ServerAddress _server;
        private readonly string _data;
        private readonly Log _log;
        private bool _checking;

        private LoginWindow(ServerAddress server, string data, Log log)
        {
            _server = server;
            _data = data;
            _log = log;
            Text = server.Cleartext ? "Arcmail — connexion NON CHIFFRÉE (mot de passe en clair)" : "Arcmail — connexion";
            Icon = Branding.Icon(16);
            AutoScaleMode = AutoScaleMode.Dpi;
            StartPosition = FormStartPosition.CenterScreen;
            Size = new Size(520, 680);
            MaximizeBox = false;
            Controls.Add(_web);
            _watch.Tick += async (s, e) => await Check();
            Shown += async (s, e) => await Start();
            FormClosed += (s, e) =>
            {
                _watch.Stop();
                _done.TrySetResult(null);
            };
        }

        /// <summary>La session ouverte, ou `null` si la personne renonce.</summary>
        public static async Task<Session?> Open(ServerAddress server, string data, Log log)
        {
            using (var window = new LoginWindow(server, data, log))
            {
                window.Show();
                return await window._done.Task;
            }
        }

        private async Task Start()
        {
            try
            {
                if (!WebViewHost.Available(_log))
                {
                    MessageBox.Show(this, WebViewHost.RuntimeMissing, "Arcmail", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                    Close();
                    return;
                }
                await WebViewHost.Prepare(_web, _data);
                _web.CoreWebView2.NavigationStarting += (s, e) => { if (!_server.Owns(e.Uri)) e.Cancel = true; };
                _web.CoreWebView2.NewWindowRequested += (s, e) => e.Handled = true;
                _web.CoreWebView2.NavigationCompleted += (s, e) =>
                {
                    if (!e.IsSuccess) _log.Write("connexion : page non chargée, état " + e.WebErrorStatus);
                };
                _web.CoreWebView2.Navigate(_server + "/");
                _watch.Start();
            }
            catch (Exception e)
            {
                _log.Write("fenêtre de connexion", e);
                if (!IsDisposed) Close();
            }
        }

        private async Task Check()
        {
            if (_checking || IsDisposed || _web.CoreWebView2 == null) return;
            _checking = true;
            try
            {
                var cookies = await _web.CoreWebView2.CookieManager.GetCookiesAsync(_server + "/");
                foreach (var cookie in cookies)
                {
                    if (cookie.Name != "arcmail_web" && cookie.Name != "arcmail_admin") continue;
                    var api = new ArchiveApi(_server, cookie.Name + "=" + cookie.Value);
                    var kept = false;
                    try
                    {
                        // Seul le serveur dit si la session vaut (elle peut attendre le second facteur).
                        var me = await api.Me(CancellationToken.None);
                        kept = _done.TrySetResult(new Session(api, me));
                        if (kept) Close();
                        return;
                    }
                    catch (SessionExpiredException) { }
                    catch (ApiException e) when (e.Status == 403) { }
                    finally
                    {
                        if (!kept) api.Dispose();
                    }
                }
            }
            catch (Exception e)
            {
                _log.Write("vérification de la session", e);
            }
            finally
            {
                _checking = false;
            }
        }

        protected override void Dispose(bool disposing)
        {
            if (disposing) _watch.Dispose();
            base.Dispose(disposing);
        }
    }
}
