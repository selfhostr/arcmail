// Le fil d'une recherche dans Outlook : se connecter au besoin, lancer, ranger les messages reçus un par un entre
// deux gestes, dire où l'on en est. Tout se passe sur le fil d'Outlook, sauf les téléchargements (ResultsRun).
using System;
using System.IO;
using System.Net.Http;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;
using Arcmail.Outlook.Core;

namespace Arcmail.Outlook
{
    internal sealed class SearchController
    {
        private readonly object _application;
        private readonly string _data, _temp;
        private readonly Log _log;
        private readonly Action _changed;
        private readonly System.Windows.Forms.Timer _pump = new System.Windows.Forms.Timer { Interval = 40 };
        private readonly StoreResults _store;
        private ListResults? _list;
        private IResults _results;
        private Session? _session;
        private ResultsRun? _run;
        private string _last = "";
        private string? _problem;
        private int _shown, _refused;
        private bool _busy;
        private Tenant[] _tenants = new Tenant[0];
        private Tenant? _tenant;
        private SearchQuery? _query;
        private string? _notice;

        public SearchController(object application, string data, Log log, Action changed)
        {
            // Les suites d'`await` doivent revenir sur le fil d'Outlook ; il n'a pas toujours de contexte.
            if (!(SynchronizationContext.Current is WindowsFormsSynchronizationContext))
                SynchronizationContext.SetSynchronizationContext(new WindowsFormsSynchronizationContext());
            _application = application;
            _data = data;
            _temp = Path.Combine(data, "tmp");
            _log = log;
            _changed = changed;
            _store = new StoreResults(application, data, log);
            _results = _store;
            _pump.Tick += (s, e) => Pump();
        }

        public bool CanShowMore => _run != null && !_run.Loading && _run.Searched && _run.HasMore && !_run.Waiting;

        /// <summary>Les clients à proposer : aucun tant qu'on n'est pas connecté, ou s'il n'y en a qu'un.</summary>
        public Tenant[] Clients => _tenants.Length > 1 ? _tenants : new Tenant[0];

        public int ClientIndex => _tenant == null ? 0 : Math.Max(0, Array.FindIndex(_tenants, t => t.Id == _tenant.Id));

        public string Status
        {
            get
            {
                if (_problem != null) return _problem;
                var run = _run;
                if (run == null) return _notice ?? " ";
                var where = _notice ?? (_tenants.Length > 1 && _tenant != null ? _tenant.Name + " : " : "");
                if (!run.Searched) return where + "recherche…";
                if (run.Total == 0) return where + "aucun message.";
                var text = where + $"{_shown} sur {run.Total}";
                if (run.Loading || run.Waiting) text += " — en cours";
                if (run.Failed + _refused > 0) text += $" — {run.Failed + _refused} manquant(s)";
                if (run.Warning != null) text += " — partiel";
                return text;
            }
        }

        private void Say(string? problem)
        {
            _problem = problem;
            _changed();
        }

        /// <summary>La session en cours, ou celle qu'ouvre la fenêtre de connexion.</summary>
        private async Task<Session?> Connect()
        {
            if (_session != null) return _session;
            var server = Config.Server().Address;
            if (server == null)
            {
                if (!SettingsDialog.Ask()) return null;
                server = Config.Server().Address;
                if (server == null) return null;
            }
            Say("Connexion…");
            _session = await LoginWindow.Open(server, _data, _log);
            Say(null);
            if (_session != null && (_session.Me.Tenants == null || _session.Me.Tenants.Length == 0))
            {
                Forget();
                Say("Ce compte n’a accès à aucune archive.");
            }
            if (_session != null && _session.Me.Tenants != null && _session.Me.Tenants.Length > 0) Choose(_session.Me.Tenants);
            return _session;
        }

        private void Choose(Tenant[] accessible)
        {
            var (chosen, lost) = Core.Tenants.Pick(accessible, Config.Tenant());
            _tenants = accessible;
            _tenant = chosen;
            _notice = lost ? $"Client précédent inaccessible, {chosen.Name} : " : null;
            if (lost) Config.SaveTenant(chosen.Id);
            _changed();
        }

        /// <summary>La personne change de client : la recherche affichée repart chez lui.</summary>
        public void Select(int index)
        {
            try
            {
                if (index < 0 || index >= _tenants.Length || _tenants[index].Id == _tenant?.Id) return;
                _tenant = _tenants[index];
                _notice = null;
                Config.SaveTenant(_tenant.Id);
                // Un dossier de l'archive n'existe que chez le client d'avant.
                if (_run != null && _query != null) Start(_tenant.Id, _query.Everywhere());
                else
                {
                    // Ce qui est affiché est d'un autre client : on ne le laisse pas sous le nouveau nom.
                    _run?.Dispose();
                    _run = null;
                    _results.Clear();
                    Say(null);
                }
            }
            catch (Exception e) { Fail("changement de client", e); }
        }

        public void Forget()
        {
            _session?.Dispose();
            _session = null;
        }

        /// <summary>L'adresse a changé : la liste des clients n'est plus celle-là.</summary>
        public void Reset()
        {
            Forget();
            _tenants = new Tenant[0];
            _tenant = null;
            _notice = null;
            _last = "";
            _query = null;
            _changed();
        }

        public async void Quick(string text)
        {
            try
            {
                text = (text ?? "").Trim();
                if (text.Length == 0) return;
                // Le champ redit sa valeur quand on le quitte : la même recherche ne repart pas.
                if (text == _last && _run != null)
                {
                    _results.Reveal();
                    return;
                }
                if (_busy) return;
                _busy = true;
                try
                {
                    var session = await Connect();
                    if (session == null) return;
                    _last = text;
                    Start(_tenant!.Id, new SearchQuery { Text = text });
                }
                finally { _busy = false; }
            }
            catch (Exception e) { Fail("recherche", e); }
        }

        public async void Advanced()
        {
            try
            {
                if (_busy) return;
                _busy = true;
                try
                {
                    var session = await Connect();
                    if (session == null) return;
                    // Les listes de la fenêtre demandent une session encore valable.
                    try { await session.Api.Me(CancellationToken.None); }
                    catch (SessionExpiredException)
                    {
                        Forget();
                        session = await Connect();
                        if (session == null) return;
                    }
                    var query = AdvancedDialog.Ask(session.Api, _tenant!, _tenants.Length > 1, _log);
                    if (query == null) return;
                    _last = "";
                    Start(_tenant!.Id, query);
                }
                finally { _busy = false; }
            }
            catch (Exception e) { Fail("recherche avancée", e); }
        }

        /// <summary>Les 50 suivants.</summary>
        public void More()
        {
            try
            {
                if (!CanShowMore) return;
                _results.Reveal();
                Load(_run!);
                _changed();
            }
            catch (Exception e) { Fail("page suivante", e); }
        }

        private void Start(string tenant, SearchQuery query)
        {
            _query = query;
            _pump.Stop();
            _run?.Dispose();
            _run = null;
            _shown = _refused = 0;
            Prepare();
            _run = new ResultsRun(tenant, query, _temp, _log.Write);
            Say(null);
            _pump.Start();
            Load(_run);
        }

        /// <summary>Le magasin, vidé des résultats précédents ; à défaut, la fenêtre de repli.</summary>
        private void Prepare()
        {
            if (_results == _store)
            {
                try
                {
                    _store.Reveal();
                    _store.Clear();
                    return;
                }
                catch (Exception e)
                {
                    _log.Write("magasin Arcmail impossible", e);
                    MessageBox.Show(
                        "Cet Outlook n’autorise pas le fichier de données Arcmail (PST) : les résultats s’affichent dans une fenêtre à part.",
                        "Arcmail", MessageBoxButtons.OK, MessageBoxIcon.Information);
                    _list = new ListResults(_application, _temp, _log);
                    _results = _list;
                }
            }
            _results.Clear();
            _results.Reveal();
        }

        private async void Load(ResultsRun run)
        {
            try
            {
                for (var attempt = 0; attempt < 2; attempt++)
                {
                    var session = await Connect();
                    if (session == null || run != _run) return;
                    try
                    {
                        var load = run.Load(session.Api);
                        _changed();
                        await load;
                        if (run == _run) _log.Write($"recherche : {run.Wanted} demandé(s) sur {run.Total}, {run.Failed} échec(s)");
                        break;
                    }
                    catch (SessionExpiredException)
                    {
                        _log.Write("session finie : reconnexion");
                        if (_session == session) Forget();
                    }
                }
                if (run == _run) _changed();
            }
            catch (ApiException e) when (run == _run) { Fail("recherche, réponse " + e.Status, e, "Le serveur a refusé la recherche."); }
            catch (HttpRequestException e) when (run == _run) { Fail("recherche", e, "Serveur injoignable."); }
            catch (Exception e) when (run == _run) { Fail("recherche", e); }
            catch (Exception e) { _log.Write("recherche remplacée", e); }
        }

        /// <summary>Un message par passage : Outlook garde la main entre deux.</summary>
        private void Pump()
        {
            var run = _run;
            if (run == null || !run.TryTake(out var ready)) return;
            try
            {
                _results.Add(ready);
                _shown++;
            }
            catch (Exception e)
            {
                _log.Write("rangement d'un résultat", e);
                TempFiles.Delete(ready.Path);
                _refused++;
            }
            _changed();
        }

        private void Fail(string where, Exception error, string said = "La recherche a échoué (détail dans le journal).")
        {
            _log.Write(where, error);
            _last = "";
            Say(said);
        }

        /// <summary>« Remettre dans un dossier » : une copie des résultats choisis, déplacée dans le dossier.</summary>
        public void Restore()
        {
            try
            {
                var chosen = _store.Selected();
                if (chosen.Count == 0)
                {
                    MessageBox.Show("Choisissez d’abord des messages dans les résultats Arcmail.", "Arcmail", MessageBoxButtons.OK, MessageBoxIcon.Information);
                    return;
                }
                dynamic folder = ((dynamic)_application).Session.PickFolder();
                if (folder == null) return;
                if ((int)folder.DefaultItemType != 0)
                {
                    MessageBox.Show("Choisissez un dossier de courrier.", "Arcmail", MessageBoxButtons.OK, MessageBoxIcon.Information);
                    return;
                }
                var done = 0;
                foreach (dynamic item in chosen)
                {
                    try
                    {
                        item.Copy().Move(folder);
                        done++;
                    }
                    catch (Exception e) { _log.Write("remise d'un message", e); }
                }
                MessageBox.Show($"{done} message(s) remis sur {chosen.Count}.", "Arcmail", MessageBoxButtons.OK,
                    done == chosen.Count ? MessageBoxIcon.Information : MessageBoxIcon.Warning);
            }
            catch (Exception e) { Fail("remise", e, "La remise a échoué (détail dans le journal)."); }
        }

        /// <summary>Au démarrage : ce qu'un arrêt brutal a laissé.</summary>
        public void Recover()
        {
            try
            {
                TempFiles.Purge(_temp);
                if (!Config.KeepResults() && _store.Exists) _store.Discard();
            }
            catch (Exception e) { _log.Write("reprise au démarrage", e); }
        }

        /// <summary>Outlook se ferme.</summary>
        public void Close()
        {
            _pump.Stop();
            _run?.Dispose();
            _run = null;
            _last = "";
            Forget();
            _list?.Clear();
            _list?.Dispose();
            _list = null;
            _results = _store;
            try
            {
                if (!Config.KeepResults() && _store.Exists) _store.Discard();
            }
            catch (Exception e) { _log.Write("nettoyage à la fermeture", e); }
            TempFiles.Purge(_temp);
        }
    }
}
