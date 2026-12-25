using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using Arcmail.Outlook.Core;
using Xunit;

public class ProtocolTests
{
    private const string Tenant = "b1f0c2a4-0000-4000-8000-000000000001";

    [Fact]
    public void Une_action_bien_formee_passe()
    {
        Assert.True(Protocol.TryParse($"{{\"type\":\"arcmail.action\",\"v\":1,\"action\":\"restore\",\"tenant\":\"{Tenant}\",\"messages\":[3,7,3]}}", out var m));
        Assert.Equal(ActionKind.Restore, m.Action);
        Assert.Equal(new long[] { 3, 7 }, m.Messages);
    }

    [Theory]
    [InlineData(null)]
    [InlineData("\"arcmail.ready\"")]
    [InlineData("{")]
    [InlineData("{\"type\":\"arcmail.ready\"}")]
    [InlineData("{\"type\":\"arcmail.ready\",\"v\":2}")]
    [InlineData("{\"type\":\"autre\",\"v\":1}")]
    [InlineData("{\"type\":\"arcmail.action\",\"v\":1,\"action\":\"delete\",\"tenant\":\"a\",\"messages\":[1]}")]
    [InlineData("{\"type\":\"arcmail.action\",\"v\":1,\"action\":\"open\",\"tenant\":\"a/../b\",\"messages\":[1]}")]
    [InlineData("{\"type\":\"arcmail.action\",\"v\":1,\"action\":\"open\",\"tenant\":\"a\\n\",\"messages\":[1]}")]
    [InlineData("{\"type\":\"arcmail.action\",\"v\":1,\"action\":\"open\",\"tenant\":\"a\",\"messages\":[1,2]}")]
    [InlineData("{\"type\":\"arcmail.action\",\"v\":1,\"action\":\"restore\",\"tenant\":\"a\",\"messages\":[]}")]
    [InlineData("{\"type\":\"arcmail.action\",\"v\":1,\"action\":\"restore\",\"tenant\":\"a\",\"messages\":[0]}")]
    [InlineData("{\"type\":\"arcmail.action\",\"v\":1,\"action\":\"restore\",\"tenant\":\"a\",\"messages\":[\"x\"]}")]
    [InlineData("{\"type\":\"arcmail.action\",\"v\":1,\"action\":\"restore\",\"tenant\":\"a\"}")]
    [InlineData("{\"type\":\"arcmail.chunk\",\"v\":1,\"request\":1,\"seq\":0,\"data\":\"pas du base64 !\"}")]
    [InlineData("{\"type\":\"arcmail.chunk\",\"v\":1,\"request\":0,\"seq\":0,\"data\":\"\"}")]
    [InlineData("{\"type\":\"arcmail.fail\",\"v\":1}")]
    public void Le_reste_est_refuse(string? json) => Assert.False(Protocol.TryParse(json, out _));

    [Fact]
    public void Une_selection_ou_un_morceau_trop_grand_est_refuse()
    {
        var ids = string.Join(",", Enumerable.Range(1, Protocol.MaxSelection + 1));
        Assert.False(Protocol.TryParse($"{{\"type\":\"arcmail.action\",\"v\":1,\"action\":\"restore\",\"tenant\":\"a\",\"messages\":[{ids}]}}", out _));
        var data = Convert.ToBase64String(new byte[Protocol.Chunk + 3]);
        Assert.False(Protocol.TryParse($"{{\"type\":\"arcmail.chunk\",\"v\":1,\"request\":1,\"seq\":0,\"data\":\"{data}\"}}", out _));
    }

    [Fact]
    public void Un_code_d_echec_inconnu_devient_failed()
    {
        Assert.True(Protocol.TryParse("{\"type\":\"arcmail.fail\",\"v\":1,\"request\":4,\"code\":\"<b>\"}", out var m));
        Assert.Equal("failed", m.Code);
    }

    [Fact]
    public void Les_mots_cherches_sont_echappes()
    {
        var json = Protocol.Navigate("search", "a\"b\\c\nd\u2028");
        Assert.Equal("{\"v\":1,\"type\":\"arcmail.navigate\",\"view\":\"search\",\"q\":\"a\\\"b\\\\c\\u000ad\\u2028\"}", json);
        Assert.Equal("{\"v\":1,\"type\":\"arcmail.navigate\",\"view\":\"browse\"}", Protocol.Navigate("browse", null));
    }
}

public class ServerTests
{
    [Theory]
    [InlineData("arcmail:8484", "https://arcmail:8484")]
    [InlineData("http://arcmail:8484", "http://arcmail:8484")]
    [InlineData(" https://mail.exemple.ch/ ", "https://mail.exemple.ch")]
    [InlineData("192.168.1.10:8484", "https://192.168.1.10:8484")]
    public void Adresses_acceptees(string input, string origin)
    {
        Assert.True(ServerAddress.TryParse(input, out var a));
        Assert.Equal(origin, a!.ToString());
    }

    [Theory]
    [InlineData("http://arcmail:8484", true)]
    [InlineData("http://192.168.1.10", true)]
    [InlineData("https://arcmail", false)]
    [InlineData("http://localhost:8484", false)]
    [InlineData("http://127.0.0.1", false)]
    [InlineData("http://[::1]:8484", false)]
    public void Le_clair_vers_une_autre_machine_se_signale(string input, bool clear)
    {
        Assert.True(ServerAddress.TryParse(input, out var a));
        Assert.Equal(clear, a!.Cleartext);
    }

    [Theory]
    [InlineData("")]
    [InlineData("file:///c:/x")]
    [InlineData("javascript:alert(1)")]
    [InlineData("http://moi:secret@arcmail")]
    [InlineData("http://arcmail/chemin")]
    [InlineData("http://arcmail?x=1")]
    [InlineData("http:\\\\arcmail")]
    public void Adresses_refusees(string input) => Assert.False(ServerAddress.TryParse(input, out _));

    [Fact]
    public void Seule_la_meme_origine_parle()
    {
        ServerAddress.TryParse("http://arcmail:8484", out var a);
        Assert.True(a!.Owns("http://ARCMAIL:8484/t/x?m=1"));
        foreach (var other in new[] { "https://arcmail:8484/", "http://arcmail:8485/", "http://arcmail.attaquant.example:8484/",
                     "http://arcmail:8484@attaquant.example/", "http://attaquant.example/http://arcmail:8484", "about:blank",
                     "data:text/html,x", "blob:http://arcmail:8484/1", "", null })
            Assert.False(a.Owns(other), other ?? "null");
    }

    [Fact]
    public void Seuls_le_web_et_mailto_sortent()
    {
        Assert.True(ServerAddress.CanOpenOutside("mailto:a@b.ch"));
        Assert.False(ServerAddress.CanOpenOutside("file:///c:/windows/system32/calc.exe"));
        Assert.False(ServerAddress.CanOpenOutside("ms-msdt:x"));
    }

    [Fact]
    public void La_strategie_de_groupe_l_emporte_meme_fautive()
    {
        var c = ServerChoice.Pick("http://a", "http://b", "http://c");
        Assert.Equal(("http://a", true), (c.Address!.ToString(), c.Locked));
        Assert.Equal("http://b", ServerChoice.Pick(null, "http://b", "http://c").Address!.ToString());
        Assert.Equal("http://c", ServerChoice.Pick("", null, "http://c").Address!.ToString());
        c = ServerChoice.Pick("ftp://faute", null, "http://c");
        Assert.True(c.Locked);
        Assert.Null(c.Address);
    }
}

public class FileTests
{
    [Fact]
    public void La_purge_n_efface_que_nos_fichiers()
    {
        var dir = Directory.CreateTempSubdirectory().FullName;
        var ours = TempFiles.New(dir, "msg");
        var theirs = Path.Combine(dir, "arcmail-notes.msg");
        File.WriteAllText(ours, "");
        File.WriteAllText(theirs, "");
        TempFiles.Purge(dir);
        Assert.False(File.Exists(ours));
        Assert.True(File.Exists(theirs));
        Directory.Delete(dir, true);
    }

    [Fact]
    public void Le_journal_ne_garde_pas_le_message_d_une_erreur()
    {
        var error = new InvalidOperationException("Objet : salaire de Paul", new IOException("paul@exemple.ch"));
        var line = Log.Format(DateTime.UnixEpoch, "remise", error);
        Assert.DoesNotContain("salaire", line);
        Assert.DoesNotContain("paul", line);
        Assert.Contains("System.IO.IOException", line);
    }
}

public class DateTests
{
    private static MailDates Read(string eml) => MailDates.Read(new MemoryStream(Encoding.UTF8.GetBytes(eml)));

    [Fact]
    public void Envoye_de_Date_recu_du_premier_Received()
    {
        var d = Read("Received: from a by b;\r\n\tTue, 3 Mar 2020 10:05:00 +0100 (CET)\r\nReceived: x; 1 Jan 1999 00:00:00 +0000\r\n"
            + "Date: Tue, 3 Mar 2020 10:00:00 +0100\r\n\r\nDate: 1 Jan 2030 00:00:00 +0000\r\n");
        Assert.Equal(new DateTime(2020, 3, 3, 9, 0, 0, DateTimeKind.Utc), d.Sent);
        Assert.Equal(new DateTime(2020, 3, 3, 9, 5, 0, DateTimeKind.Utc), d.Received);
    }

    [Theory]
    [InlineData("14 Jul 98 8:30 EST", "1998-07-14T13:30:00")]
    [InlineData("Thu, 29 Feb 2024 23:59:60 -0230", "2024-03-01T02:29:59")]
    public void Vieilles_formes(string value, string utc) =>
        Assert.Equal(utc, MailDates.Parse(value)!.Value.ToString("s"));

    [Theory]
    [InlineData("hier")]
    [InlineData("31 Feb 2020 10:00:00 +0000")]
    [InlineData("1 Jan 0001 00:00:00 +0100")]
    public void Une_date_illisible_est_absente(string value) => Assert.Null(MailDates.Parse(value));
}

public class RunnerTests : IDisposable
{
    private readonly string _temp = Directory.CreateTempSubdirectory().FullName;
    private readonly List<string> _sent = new();
    private readonly Queue<Action> _later = new();
    private readonly Fake _outlook = new();
    private readonly ActionRunner _runner;

    public RunnerTests() => _runner = new ActionRunner(_sent.Add, _later.Enqueue, _outlook, _temp, (_, _) => { });

    public void Dispose() => Directory.Delete(_temp, true);

    private sealed class Fake : IMailbox
    {
        public object? Folder = "Courrier";
        public int Asked;
        public bool Refuse;
        public readonly List<(string What, string Content)> Done = new();
        public object? PickFolder() { Asked++; return Folder; }
        public void Show(ActionKind action, string path) => Take(action.ToString(), path);
        public void Restore(string path, object folder) => Take("Restore " + folder, path);
        private void Take(string what, string path)
        {
            if (Refuse) throw new InvalidOperationException();
            Done.Add((what, File.ReadAllText(path)));
        }
    }

    private void Run() { while (_later.Count > 0) _later.Dequeue()(); }
    private void Action(ActionKind kind, params long[] ids) =>
        _runner.Handle(new PageMessage { Kind = PageKind.Action, Action = kind, Tenant = "t", Messages = ids });
    private void Chunk(int request, int seq, string text, bool last)
    {
        _runner.Handle(new PageMessage { Kind = PageKind.Chunk, Request = request, Seq = seq, Data = Encoding.UTF8.GetBytes(text), Last = last });
        Run();
    }
    private void Fail(int request, string code)
    {
        _runner.Handle(new PageMessage { Kind = PageKind.Fail, Request = request, Code = code });
        Run();
    }

    [Fact]
    public void Rien_ne_touche_Outlook_dans_l_evenement_de_la_page()
    {
        Action(ActionKind.Restore, 1);
        Assert.Equal(0, _outlook.Asked);
        Assert.Empty(_sent);
    }

    [Fact]
    public void Un_message_en_morceaux_arrive_entier_et_le_fichier_est_efface()
    {
        Action(ActionKind.Open, 5);
        Run();
        Assert.Contains("\"arcmail.fetch\",\"request\":1,\"tenant\":\"t\",\"message\":5", _sent[^1]);
        Chunk(1, 0, "Subject: ", false);
        Assert.Contains("arcmail.next", _sent[^1]);
        Chunk(1, 1, "x", true);
        Assert.Equal(("Open", "Subject: x"), _outlook.Done.Single());
        Assert.Contains("\"done\":1,\"total\":1}", _sent[^1]);
        Assert.False(_runner.Busy);
        Assert.Empty(Directory.GetFiles(_temp));
    }

    [Fact]
    public void Une_selection_demande_le_dossier_une_fois_et_continue_apres_un_manque()
    {
        Action(ActionKind.Restore, 1, 2, 3);
        Run();
        Chunk(1, 0, "a", true);
        Fail(2, "not_found");
        Chunk(3, 0, "c", true);
        Assert.Equal(1, _outlook.Asked);
        Assert.Equal(new[] { "a", "c" }, _outlook.Done.Select(d => d.Content));
        Assert.Contains("\"done\":2,\"total\":3,\"code\":\"not_found\"", _sent[^1]);
    }

    [Fact]
    public void Une_session_finie_arrete_tout()
    {
        Action(ActionKind.Restore, 1, 2);
        Run();
        Fail(1, "unauthorized");
        Assert.Single(_sent, s => s.Contains("arcmail.fetch"));
        Assert.Contains("\"done\":0,\"total\":2,\"code\":\"unauthorized\"", _sent[^1]);
    }

    [Fact]
    public void Renoncer_au_dossier_ne_demande_aucun_message()
    {
        _outlook.Folder = null;
        Action(ActionKind.Restore, 1);
        Run();
        Assert.Contains("\"code\":\"cancelled\"", Assert.Single(_sent));
    }

    [Fact]
    public void Un_refus_d_Outlook_est_dit()
    {
        _outlook.Refuse = true;
        Action(ActionKind.Reply, 1);
        Run();
        Chunk(1, 0, "a", true);
        Assert.Contains("\"done\":0,\"total\":1,\"code\":\"outlook\"", _sent[^1]);
        Assert.Empty(Directory.GetFiles(_temp));
    }

    [Fact]
    public void Un_morceau_hors_suite_abandonne_le_message()
    {
        Action(ActionKind.Open, 1);
        Run();
        Chunk(1, 1, "a", true);
        Assert.Empty(_outlook.Done);
        Assert.Contains(_sent, s => s.Contains("arcmail.cancel"));
        Assert.Contains("\"code\":\"failed\"", _sent[^1]);
        Assert.Empty(Directory.GetFiles(_temp));
    }

    [Fact]
    public void Une_seconde_action_est_refusee_et_la_premiere_continue()
    {
        Action(ActionKind.Open, 1);
        Run();
        Action(ActionKind.Forward, 2);
        Assert.Contains("\"code\":\"busy\"", _sent[^1]);
        Chunk(1, 0, "a", true);
        Assert.Single(_outlook.Done);
    }

    [Fact]
    public void Apres_un_abandon_les_retardataires_sont_ignores()
    {
        Action(ActionKind.Open, 1);
        Run();
        Chunk(1, 0, "a", false);
        _runner.Abort();
        Assert.Contains("arcmail.cancel", _sent[^1]);
        var count = _sent.Count;
        Chunk(1, 1, "b", true);
        Assert.Equal(count, _sent.Count);
        Assert.Empty(_outlook.Done);
        Assert.Empty(Directory.GetFiles(_temp));
        Assert.False(_runner.Busy);
    }
}
