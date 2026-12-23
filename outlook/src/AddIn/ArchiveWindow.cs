// « Parcourir », en attendant les dossiers dans Outlook : l'interface de consultation du serveur dans WebView2. Elle n'écoute que l'origine
// configurée, ne donne aucun objet à la page, et remet les actions à plus tard pour ne jamais ouvrir une fenêtre
// d'Outlook dans un évènement de WebView2.
using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Threading;
using System.Windows.Forms;
using Arcmail.Outlook.Core;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

namespace Arcmail.Outlook
{
    internal sealed class ArchiveWindow : Form
    {
        private readonly string _data;
        private readonly Log _log;
        private readonly Mailbox _mailbox;
        private readonly Panel _error = new Panel { Dock = DockStyle.Fill, Visible = false };
        private readonly Label _errorText = new Label { AutoSize = true, MaximumSize = new Size(560, 0), Location = new Point(32, 32) };
        private readonly Button _retry = new Button { Text = "Réessayer", AutoSize = true };

        private WebView2? _web;
        private ActionRunner? _runner;
        private ServerAddress? _server;
        private bool _starting, _ready, _closing;
        private (string View, string? Query)? _pending;

        public ArchiveWindow(object application, string data, Log log)
        {
            // Les suites d'`await` doivent revenir sur le fil d'Outlook ; il n'a pas toujours de contexte.
            if (!(SynchronizationContext.Current is WindowsFormsSynchronizationContext))
                SynchronizationContext.SetSynchronizationContext(new WindowsFormsSynchronizationContext());
            _data = data;
            _log = log;
            _mailbox = new Mailbox(application, Path.Combine(data, "tmp"), this);
            TempFiles.Purge(Path.Combine(data, "tmp"));

            Text = "Arcmail";
            Icon = Branding.Icon(16);
            AutoScaleMode = AutoScaleMode.Dpi;
            StartPosition = FormStartPosition.CenterScreen;
            var screen = Screen.FromPoint(Cursor.Position).WorkingArea;
            Size = new Size(Math.Min(1440, screen.Width * 9 / 10), Math.Min(900, screen.Height * 9 / 10));
            BackColor = Color.FromArgb(7, 8, 10);
            _error.BackColor = SystemColors.Window;
            _error.Controls.Add(_errorText);
            _error.Controls.Add(_retry);
            _retry.Click += (s, e) => Reload();
            Controls.Add(_error);
        }

        /// <summary>Montre la fenêtre sur la vue demandée par le ruban.</summary>
        public void Open(string view, string? query)
        {
            _pending = (view, query);
            Show();
            if (WindowState == FormWindowState.Minimized) WindowState = FormWindowState.Normal;
            Activate();
            if (_web == null) Start();
            else Flush();
        }

        public void Reload()
        {
            _runner?.Abort();
            _ready = false;
            _error.Visible = false;
            var web = _web;
            _web = null;
            if (web != null)
            {
                Controls.Remove(web);
                web.Dispose();
            }
            if (Visible) Start();
        }

        public void Shutdown()
        {
            _closing = true;
            _runner?.Abort();
            Dispose();
            TempFiles.Purge(Path.Combine(_data, "tmp"));
        }

        protected override void OnFormClosing(FormClosingEventArgs e)
        {
            // Fermer cache : la session et la page restent pour la fois suivante.
            if (!_closing && e.CloseReason == CloseReason.UserClosing)
            {
                e.Cancel = true;
                Guard("fermeture de la fenêtre", () => _runner?.Abort());
                Hide();
            }
            base.OnFormClosing(e);
        }

        private void Guard(string where, Action action)
        {
            try { action(); }
            catch (Exception e) { _log.Write(where, e); }
        }

        private async void Start()
        {
            if (_starting) return;
            _starting = true;
            try
            {
                _error.Visible = false;
                _server = Config.Server().Address;
                if (_server == null)
                {
                    Fail("Aucune adresse de serveur. Onglet Arcmail, bouton « Serveur ».");
                    return;
                }
                if (!WebViewHost.Available(_log))
                {
                    Fail(WebViewHost.RuntimeMissing);
                    return;
                }
                var web = new WebView2 { Dock = DockStyle.Fill, DefaultBackgroundColor = BackColor };
                Controls.Add(web);
                web.BringToFront();
                await WebViewHost.Prepare(web, _data);
                if (IsDisposed) return;
                _web = web;
                Wire(web.CoreWebView2);
                web.CoreWebView2.Navigate(_server.ToString() + "/");
            }
            catch (Exception e)
            {
                _log.Write("démarrage de la vue", e);
                Guard("message d'échec", () => Fail("Arcmail ne peut pas s’afficher. Détail dans " + Path.Combine(_data, "arcmail.log")));
            }
            finally
            {
                _starting = false;
            }
        }

        private void Wire(CoreWebView2 core)
        {
            var server = _server!;
            var runner = new ActionRunner(
                json => Guard("envoi à la page", () => core.PostWebMessageAsJson(json)),
                action => BeginInvoke((Action)(() => Guard("action", action))),
                _mailbox, Path.Combine(_data, "tmp"), _log.Write);
            _runner = runner;

            // Seul le document du haut est écouté : les cadres (corps d'un mail) ne sont jamais abonnés.
            core.WebMessageReceived += (s, e) => Guard("message de la page", () =>
            {
                if (!server.Owns(e.Source) || !Protocol.TryParse(e.WebMessageAsJson, out var message)) return;
                if (message.Kind != PageKind.Ready) runner.Handle(message);
                else
                {
                    _ready = true;
                    core.PostWebMessageAsJson(Protocol.Hello());
                    Flush();
                }
            });
            core.NavigationStarting += (s, e) => Guard("navigation", () =>
            {
                if (server.Owns(e.Uri)) return;
                e.Cancel = true;
                Outside(e.Uri);
            });
            // Un nouveau document : ce qui était attendu de l'ancien ne viendra plus.
            core.ContentLoading += (s, e) => Guard("chargement", () =>
            {
                _ready = false;
                runner.Abort();
            });
            core.NewWindowRequested += (s, e) => Guard("nouvelle fenêtre", () =>
            {
                e.Handled = true;
                Outside(e.Uri);
            });
            core.NavigationCompleted += (s, e) => Guard("fin de navigation", () =>
            {
                if (e.IsSuccess || e.WebErrorStatus == CoreWebView2WebErrorStatus.OperationCanceled) return;
                Fail("Le serveur ne répond pas : " + server + "\nVérifiez le réseau, ou l’adresse (onglet Arcmail, « Serveur »).");
            });
            core.ProcessFailed += (s, e) => Guard("panne de la vue", () =>
            {
                runner.Abort();
                Fail("La vue s’est arrêtée.");
            });
        }

        /// <summary>Un lien hors du serveur va au navigateur de Windows, s'il est du web ou une adresse.</summary>
        private void Outside(string url)
        {
            if (ServerAddress.CanOpenOutside(url)) Process.Start(new ProcessStartInfo(url) { UseShellExecute = true });
        }

        private void Flush()
        {
            if (!_ready || _pending == null || _web == null) return;
            var (view, query) = _pending.Value;
            _pending = null;
            _web.CoreWebView2.PostWebMessageAsJson(Protocol.Navigate(view, query));
        }

        private void Fail(string text)
        {
            _errorText.Text = text;
            _retry.Location = new Point(32, _errorText.Bottom + 16);
            _error.Visible = true;
            _error.BringToFront();
        }
    }
}
