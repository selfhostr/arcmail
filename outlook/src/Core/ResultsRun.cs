// Une recherche : la page demandée au serveur, puis les originaux téléchargés hors du fil d'Outlook, les petits
// d'abord. Les fichiers complets attendent dans une file que le fil d'Outlook vide un par un. Une nouvelle
// recherche annule la précédente.
using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

namespace Arcmail.Outlook.Core
{
    public sealed class Ready
    {
        public Ready(Hit hit, string path)
        {
            Hit = hit;
            Path = path;
        }

        public Hit Hit { get; }
        public string Path { get; }
    }

    public sealed class ResultsRun : IDisposable
    {
        public const int PageSize = 50;
        private const int Parallel = 3;

        private readonly string _tenant, _temp;
        private readonly SearchQuery _query;
        private readonly Action<string, Exception?> _log;
        private readonly CancellationTokenSource _cancel = new CancellationTokenSource();
        private readonly ConcurrentQueue<Ready> _ready = new ConcurrentQueue<Ready>();
        private readonly object _lock = new object();
        private readonly List<Hit> _pending = new List<Hit>();
        private string? _next;
        private bool _searched;
        private int _wanted, _failed, _loading;

        public ResultsRun(string tenant, SearchQuery query, string temp, Action<string, Exception?> log)
        {
            _tenant = tenant;
            _query = query;
            _temp = temp;
            _log = log;
        }

        /// <summary>Ce que le serveur dit correspondre.</summary>
        public long Total { get; private set; }
        /// <summary>Messages des pages reçues.</summary>
        public int Wanted => _wanted;
        /// <summary>Messages qui ne viendront pas (trop gros, disparus, réseau).</summary>
        public int Failed => _failed;
        /// <summary>L'avertissement d'un index en retard : les résultats sont partiels.</summary>
        public string? Warning { get; private set; }
        public bool Loading => _loading != 0;
        public bool Searched => _searched;
        public bool Cancelled => _cancel.IsCancellationRequested;
        /// <summary>Une page suivante existe, ou des messages de celle-ci restent à prendre.</summary>
        public bool HasMore
        {
            get { lock (_lock) return !_searched || _next != null || _pending.Count > 0; }
        }

        public bool TryTake(out Ready ready) => _ready.TryDequeue(out ready!);

        public bool Waiting => !_ready.IsEmpty;

        /// <summary>
        /// La page suivante, ou la reprise de celle qu'une session finie a interrompue (SessionExpiredException :
        /// se reconnecter puis rappeler avec la nouvelle session). Annulée : rend la main sans rien lever.
        /// </summary>
        public async Task Load(ArchiveApi api)
        {
            if (Interlocked.Exchange(ref _loading, 1) != 0) return;
            try
            {
                var cancel = _cancel.Token;
                bool search;
                lock (_lock) search = _pending.Count == 0 && (!_searched || _next != null);
                if (search)
                {
                    var page = await api.Search(_tenant, _query, _next, PageSize, cancel).ConfigureAwait(false);
                    var hits = page.Hits ?? new Hit[0];
                    lock (_lock)
                    {
                        _next = page.Next;
                        _searched = true;
                        Total = page.Total;
                        Warning = page.Complete ? null : page.Warning ?? "Résultats partiels : index en retard.";
                        _pending.AddRange(hits.OrderBy(h => h.Size));
                        _wanted += hits.Length;
                    }
                }
                await Fetch(api, cancel).ConfigureAwait(false);
            }
            catch (OperationCanceledException) when (_cancel.IsCancellationRequested) { }
            finally
            {
                Interlocked.Exchange(ref _loading, 0);
            }
        }

        private async Task Fetch(ArchiveApi api, CancellationToken cancel)
        {
            Hit[] todo;
            lock (_lock) todo = _pending.ToArray();
            using (var stop = CancellationTokenSource.CreateLinkedTokenSource(cancel))
            using (var slots = new SemaphoreSlim(Parallel))
            {
                SessionExpiredException? expired = null;
                var tasks = new List<Task>();
                foreach (var hit in todo)
                {
                    try { await slots.WaitAsync(stop.Token).ConfigureAwait(false); }
                    catch (OperationCanceledException) { break; }
                    tasks.Add(Task.Run(async () =>
                    {
                        var path = TempFiles.New(_temp, "eml");
                        try
                        {
                            await api.Download(_tenant, hit.Id, path, stop.Token).ConfigureAwait(false);
                            lock (_lock) _pending.Remove(hit);
                            if (cancel.IsCancellationRequested) TempFiles.Delete(path);
                            else _ready.Enqueue(new Ready(hit, path));
                        }
                        catch (SessionExpiredException e)
                        {
                            // Le message reste à prendre.
                            expired = e;
                            stop.Cancel();
                        }
                        catch (OperationCanceledException) when (stop.IsCancellationRequested) { }
                        catch (Exception e)
                        {
                            _log("téléchargement d'un message", e);
                            lock (_lock) _pending.Remove(hit);
                            Interlocked.Increment(ref _failed);
                        }
                        finally
                        {
                            slots.Release();
                        }
                    }));
                }
                await Task.WhenAll(tasks).ConfigureAwait(false);
                if (expired != null && !cancel.IsCancellationRequested) throw expired;
            }
        }

        /// <summary>Annule et efface les originaux qui attendaient.</summary>
        public void Dispose()
        {
            _cancel.Cancel();
            while (_ready.TryDequeue(out var ready)) TempFiles.Delete(ready.Path);
        }
    }
}
