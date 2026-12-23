using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Http;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using Arcmail.Outlook.Core;
using Xunit;

/// <summary>Un serveur de papier : la recherche rend les messages donnés, `raw` rend leur contenu.</summary>
internal sealed class FakeServer : HttpMessageHandler
{
    public readonly List<string> Asked = new List<string>();
    public Func<long, HttpResponseMessage?> Raw = _ => null;
    public Queue<string> Pages = new Queue<string>();

    protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancel)
    {
        var path = request.RequestUri!.AbsolutePath;
        var body = request.Content == null ? "" : await request.Content.ReadAsStringAsync(cancel);
        lock (Asked) Asked.Add(request.Method + " " + path + " " + body);
        if (path.EndsWith("/search")) return Json(Pages.Dequeue());
        var id = long.Parse(path.Split('/')[^2]);
        return Raw(id) ?? Bytes("message " + id);
    }

    public static HttpResponseMessage Json(string json) =>
        new HttpResponseMessage { Content = new StringContent(json, Encoding.UTF8, "application/json") };

    public static HttpResponseMessage Bytes(string text) => new HttpResponseMessage { Content = new StringContent(text) };

    public static string Page(long total, string? next, params (long Id, long Size)[] hits) =>
        "{\"total\":" + total + ",\"complete\":true,\"next\":" + (next == null ? "null" : "\"" + next + "\"") + ",\"hits\":["
        + string.Join(",", hits.Select(h => "{\"id\":" + h.Id + ",\"size\":" + h.Size + ",\"subject\":\"s\",\"date\":\"2026-01-01T00:00:00Z\",\"from\":[],\"score\":1}"))
        + "]}";
}

public sealed class SearchTests : IDisposable
{
    private readonly string _temp = Path.Combine(Path.GetTempPath(), "arcmail-tests-" + Guid.NewGuid().ToString("N"));
    private readonly FakeServer _server = new FakeServer();

    public void Dispose()
    {
        if (Directory.Exists(_temp)) Directory.Delete(_temp, true);
    }

    private ArchiveApi Api()
    {
        ServerAddress.TryParse("http://arcmail:8484", out var address);
        return new ArchiveApi(address!, "arcmail_web=arcs_x", _server);
    }

    private ResultsRun Run(string text = "facture") =>
        new ResultsRun("t1", new SearchQuery { Text = text }, _temp, (_, _) => { });

    private static List<Ready> Take(ResultsRun run)
    {
        var taken = new List<Ready>();
        while (run.TryTake(out var ready)) taken.Add(ready);
        return taken;
    }

    private int Files() => Directory.Exists(_temp) ? Directory.GetFiles(_temp).Length : 0;

    [Fact]
    public void La_demande_ne_porte_que_ce_qui_est_rempli_et_l_echappe()
    {
        var json = new SearchQuery { Text = " a\"b ", From = "x@y", WithAttachment = true, Folder = 7 }.ToJson("c", 50);
        Assert.Equal("{\"sort\":\"newest\",\"limit\":50,\"text\":\"a\\\"b\",\"from\":\"x@y\",\"has_attachment\":true,\"folders\":[7],\"cursor\":\"c\"}", json);
        var days = new SearchQuery { Since = new DateTime(2026, 3, 1), Until = new DateTime(2026, 3, 1) }.ToJson(null, 1);
        Assert.Contains("\"date_from\":\"", days);
        Assert.Contains("\"date_to\":\"", days);
        Assert.True(new SearchQuery { Text = "  " }.IsEmpty);
    }

    [Fact]
    public async Task Une_page_arrive_entiere_et_la_suivante_suit_son_curseur()
    {
        _server.Pages.Enqueue(FakeServer.Page(3, "c2", (1, 9000), (2, 10)));
        _server.Pages.Enqueue(FakeServer.Page(3, null, (3, 5)));
        using var api = Api();
        using var run = Run();
        Assert.True(run.HasMore);

        await run.Load(api);
        var first = Take(run);
        Assert.Equal(new long[] { 1, 2 }, first.Select(r => r.Hit.Id).OrderBy(i => i));
        Assert.All(first, r => Assert.Equal("message " + r.Hit.Id, File.ReadAllText(r.Path)));
        Assert.Equal(3, run.Total);
        Assert.True(run.HasMore);

        await run.Load(api);
        Assert.Equal(3, Assert.Single(Take(run)).Hit.Id);
        Assert.False(run.HasMore);
        Assert.Contains("\"cursor\":\"c2\"", _server.Asked.Last(a => a.Contains("/search")));
    }

    [Fact]
    public async Task Un_message_tronque_ou_refuse_ne_sort_jamais()
    {
        _server.Pages.Enqueue(FakeServer.Page(3, null, (1, 1), (2, 2), (3, 3)));
        _server.Raw = id =>
        {
            if (id == 2) return new HttpResponseMessage(HttpStatusCode.NotFound);
            if (id != 3) return null;
            var cut = new ByteArrayContent(new byte[4]);
            cut.Headers.ContentLength = 4000;
            return new HttpResponseMessage { Content = cut };
        };
        using var api = Api();
        using var run = Run();
        await run.Load(api);
        Assert.Equal(1, Assert.Single(Take(run)).Hit.Id);
        Assert.Equal(2, run.Failed);
        Assert.Equal(1, Files());
    }

    [Fact]
    public async Task Une_session_finie_garde_le_message_pour_la_suivante()
    {
        _server.Pages.Enqueue(FakeServer.Page(1, null, (1, 1)));
        _server.Raw = _ => new HttpResponseMessage(HttpStatusCode.Unauthorized);
        using var api = Api();
        using var run = Run();
        await Assert.ThrowsAsync<SessionExpiredException>(() => run.Load(api));
        Assert.Empty(Take(run));
        Assert.True(run.HasMore);
        Assert.Equal(0, run.Failed);

        _server.Raw = _ => null;
        await run.Load(api);
        Assert.Single(Take(run));
        Assert.Single(_server.Asked, a => a.Contains("/search"));
    }

    [Fact]
    public async Task Une_recherche_remplacee_ne_livre_rien_et_ne_laisse_aucun_fichier()
    {
        _server.Pages.Enqueue(FakeServer.Page(2, null, (1, 1), (2, 2)));
        using var api = Api();
        var run = Run();
        await run.Load(api);
        Assert.Equal(2, Files());
        run.Dispose();
        Assert.Empty(Take(run));
        Assert.Equal(0, Files());
        await run.Load(api);
        Assert.Empty(Take(run));
    }

    [Fact]
    public void Le_client_retenu_sert_tant_qu_il_est_accessible()
    {
        var all = new[] { new Tenant { Id = "a" }, new Tenant { Id = "b" } };
        Assert.Equal(("b", false), Picked(all, "b"));
        Assert.Equal(("a", false), Picked(all, null));
        Assert.Equal(("a", true), Picked(all, "parti"));
    }

    private static (string, bool) Picked(Tenant[] all, string? saved)
    {
        var (tenant, lost) = Tenants.Pick(all, saved);
        return (tenant.Id, lost);
    }

    [Fact]
    public void Seuls_nos_messages_intacts_s_effacent_et_le_registre_reste()
    {
        var path = Path.Combine(_temp, "registre");
        var when = new DateTime(2026, 1, 2, 3, 4, 5);
        new Ledger(path).Add("00AB", when);
        var ledger = new Ledger(path);
        Assert.True(ledger.MayDelete("00ab", true, when));
        Assert.False(ledger.MayDelete("00AB", false, when));
        Assert.False(ledger.MayDelete("00AB", true, when.AddSeconds(1)));
        Assert.False(ledger.MayDelete("00CD", true, when));
        ledger.Keep(new string[0]);
        Assert.False(new Ledger(path).MayDelete("00AB", true, when));
    }
}
