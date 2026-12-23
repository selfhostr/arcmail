// Le serveur Arcmail vu du complément : la session ouverte dans la fenêtre de connexion (son cookie, gardé en
// mémoire seulement), la recherche et l'original des messages. Lecture seule : rien ici ne modifie l'archive.
using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Http;
using System.Runtime.Serialization;
using System.Runtime.Serialization.Json;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace Arcmail.Outlook.Core
{
    /// <summary>La session est finie : la fenêtre de connexion revient, puis on reprend.</summary>
    public sealed class SessionExpiredException : Exception { }

    public sealed class ApiException : Exception
    {
        public ApiException(int status, string code) : base(code)
        {
            Status = status;
            Code = code;
        }

        public int Status { get; }
        public string Code { get; }
    }

    public static class Tenants
    {
        /// <summary>Le client où chercher : celui retenu s'il est toujours accessible, sinon le premier.</summary>
        /// <returns>`Lost` : un client était retenu et ne l'est plus.</returns>
        public static (Tenant Chosen, bool Lost) Pick(Tenant[] accessible, string? saved)
        {
            foreach (var tenant in accessible)
                if (tenant.Id == saved) return (tenant, false);
            return (accessible[0], !string.IsNullOrEmpty(saved));
        }
    }

    public sealed class SearchQuery
    {
        public string Text = "", From = "", To = "";
        /// <summary>Jours en heure locale, compris l'un et l'autre.</summary>
        public DateTime? Since, Until;
        public bool WithAttachment;
        public long? Folder, Archive;

        /// <summary>La même demande sans dossier ni archive, pour un autre client.</summary>
        public SearchQuery Everywhere()
        {
            var copy = (SearchQuery)MemberwiseClone();
            copy.Archive = copy.Folder = null;
            return copy;
        }

        public bool IsEmpty =>
            Text.Trim().Length == 0 && From.Trim().Length == 0 && To.Trim().Length == 0
            && Since == null && Until == null && !WithAttachment && Folder == null && Archive == null;

        public string ToJson(string? cursor, int limit)
        {
            var json = new StringBuilder("{\"sort\":\"newest\",\"limit\":").Append(limit.ToString(CultureInfo.InvariantCulture));
            void Add(string name, string value)
            {
                if (value.Length == 0) return;
                json.Append(",\"").Append(name).Append("\":");
                Protocol.Quote(json, value);
            }
            Add("text", Text.Trim());
            Add("from", From.Trim());
            Add("to", To.Trim());
            if (Since != null) Add("date_from", Instant(Since.Value.Date));
            if (Until != null) Add("date_to", Instant(Until.Value.Date.AddDays(1).AddSeconds(-1)));
            if (WithAttachment) json.Append(",\"has_attachment\":true");
            if (Archive != null) json.Append(",\"archives\":[").Append(Archive.Value.ToString(CultureInfo.InvariantCulture)).Append(']');
            if (Folder != null) json.Append(",\"folders\":[").Append(Folder.Value.ToString(CultureInfo.InvariantCulture)).Append(']');
            if (cursor != null) Add("cursor", cursor);
            return json.Append('}').ToString();
        }

        private static string Instant(DateTime local) =>
            DateTime.SpecifyKind(local, DateTimeKind.Local).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ", CultureInfo.InvariantCulture);
    }

    [DataContract]
    public sealed class Hit
    {
        [DataMember(Name = "id")] public long Id;
        [DataMember(Name = "size")] public long Size;
        [DataMember(Name = "subject")] public string? Subject;
        [DataMember(Name = "date")] public string? Date;
        [DataMember(Name = "from")] public Person[]? From;
    }

    [DataContract]
    public sealed class Person
    {
        [DataMember(Name = "address")] public string? Address;
        [DataMember(Name = "name")] public string? Name;
    }

    [DataContract]
    public sealed class SearchPage
    {
        [DataMember(Name = "hits")] public Hit[]? Hits;
        [DataMember(Name = "total")] public long Total;
        [DataMember(Name = "complete")] public bool Complete;
        [DataMember(Name = "warning")] public string? Warning;
        [DataMember(Name = "next")] public string? Next;
    }

    [DataContract]
    public sealed class Tenant
    {
        [DataMember(Name = "id")] public string Id = "";
        [DataMember(Name = "name")] public string Name = "";
        public override string ToString() => Name;
    }

    [DataContract]
    public sealed class Me
    {
        [DataMember(Name = "login")] public string? Login;
        [DataMember(Name = "tenants")] public Tenant[]? Tenants;
    }

    [DataContract]
    public sealed class ArchiveInfo
    {
        [DataMember(Name = "id")] public long Id;
        [DataMember(Name = "name")] public string Name = "";
    }

    [DataContract]
    public sealed class FolderInfo
    {
        [DataMember(Name = "id")] public long Id;
        [DataMember(Name = "path")] public string[]? Path;
    }

    public sealed class ArchiveApi : IDisposable
    {
        private static readonly TimeSpan Silence = TimeSpan.FromSeconds(60);
        private const long MaxJson = 16L * 1024 * 1024;

        private readonly HttpClient _http;
        private readonly string _origin;

        /// <param name="cookie">`nom=valeur`, tel que le serveur l'a posé</param>
        /// <param name="handler">pour les essais</param>
        public ArchiveApi(ServerAddress server, string cookie, HttpMessageHandler? handler = null)
        {
            _origin = server.ToString();
            // Ni redirection ni cookies gardés : la session ne part que vers le serveur réglé.
            _http = new HttpClient(handler ?? new HttpClientHandler { UseCookies = false, AllowAutoRedirect = false })
            {
                BaseAddress = new Uri(_origin + "/api/v1/"),
                Timeout = Silence,
            };
            _http.DefaultRequestHeaders.Add("Cookie", cookie);
            // Exigés par le serveur pour toute écriture par cookie ; la recherche est un POST.
            _http.DefaultRequestHeaders.Add("Origin", _origin);
            _http.DefaultRequestHeaders.Add("X-Arcmail-Client", "web");
        }

        public void Dispose() => _http.Dispose();

        public Task<Me> Me(CancellationToken cancel) => Read<Me>(new HttpRequestMessage(HttpMethod.Get, "auth/me"), cancel);

        public Task<SearchPage> Search(string tenant, SearchQuery query, string? cursor, int limit, CancellationToken cancel) =>
            Read<SearchPage>(new HttpRequestMessage(HttpMethod.Post, $"tenants/{Uri.EscapeDataString(tenant)}/search")
            {
                Content = new StringContent(query.ToJson(cursor, limit), Encoding.UTF8, "application/json"),
            }, cancel);

        public Task<ArchiveInfo[]> Archives(string tenant, CancellationToken cancel) =>
            Read<ArchiveInfo[]>(new HttpRequestMessage(HttpMethod.Get, $"tenants/{Uri.EscapeDataString(tenant)}/archives"), cancel);

        public Task<FolderInfo[]> Folders(string tenant, long archive, CancellationToken cancel) =>
            Read<FolderInfo[]>(new HttpRequestMessage(HttpMethod.Get,
                $"tenants/{Uri.EscapeDataString(tenant)}/archives/{archive.ToString(CultureInfo.InvariantCulture)}/folders"), cancel);

        /// <summary>L'original, en entier ou pas du tout : le fichier n'existe au retour que s'il est complet.</summary>
        public async Task Download(string tenant, long message, string path, CancellationToken cancel)
        {
            var url = $"tenants/{Uri.EscapeDataString(tenant)}/messages/{message.ToString(CultureInfo.InvariantCulture)}/raw";
            var done = false;
            try
            {
                using (var silence = CancellationTokenSource.CreateLinkedTokenSource(cancel))
                using (var response = await Send(new HttpRequestMessage(HttpMethod.Get, url), cancel).ConfigureAwait(false))
                using (silence.Token.Register(response.Dispose))
                {
                    var length = response.Content.Headers.ContentLength;
                    if (length > Protocol.MaxMessage) throw new ApiException(200, "too_large");
                    using (var from = await response.Content.ReadAsStreamAsync().ConfigureAwait(false))
                    using (var to = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                    {
                        var buffer = new byte[64 * 1024];
                        long total = 0;
                        while (true)
                        {
                            silence.CancelAfter(Silence);
                            var read = await from.ReadAsync(buffer, 0, buffer.Length, silence.Token).ConfigureAwait(false);
                            if (read == 0) break;
                            total += read;
                            if (total > Protocol.MaxMessage) throw new ApiException(200, "too_large");
                            await to.WriteAsync(buffer, 0, read).ConfigureAwait(false);
                        }
                        silence.Token.ThrowIfCancellationRequested();
                        if (total == 0 || (length != null && total != length)) throw new ApiException(200, "truncated");
                        done = true;
                    }
                }
            }
            catch (Exception e) when (!(e is ApiException || e is SessionExpiredException) && cancel.IsCancellationRequested)
            {
                throw new OperationCanceledException(cancel);
            }
            finally
            {
                if (!done) TempFiles.Delete(path);
            }
        }

        private async Task<HttpResponseMessage> Send(HttpRequestMessage request, CancellationToken cancel)
        {
            var response = await _http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, cancel).ConfigureAwait(false);
            if (response.IsSuccessStatusCode) return response;
            var status = (int)response.StatusCode;
            response.Dispose();
            if (response.StatusCode == HttpStatusCode.Unauthorized) throw new SessionExpiredException();
            throw new ApiException(status, "http_" + status.ToString(CultureInfo.InvariantCulture));
        }

        private async Task<T> Read<T>(HttpRequestMessage request, CancellationToken cancel)
        {
            using (var response = await Send(request, cancel).ConfigureAwait(false))
            {
                if (response.Content.Headers.ContentLength > MaxJson) throw new ApiException(200, "too_large");
                await response.Content.LoadIntoBufferAsync(MaxJson).ConfigureAwait(false);
                using (var stream = await response.Content.ReadAsStreamAsync().ConfigureAwait(false))
                    return (T)new DataContractJsonSerializer(typeof(T)).ReadObject(stream)!;
            }
        }
    }
}
