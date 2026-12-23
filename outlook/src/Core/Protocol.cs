// Ce que la page et le complément se disent par `postMessage` (docs/outlook.md). Côté page : web/apps/mail/src/host.
// Tout message de la page est vérifié ici avant d'agir : forme, bornes, nombre.
using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Runtime.Serialization;
using System.Runtime.Serialization.Json;
using System.Text;
using System.Text.RegularExpressions;

namespace Arcmail.Outlook.Core
{
    public enum PageKind { Ready, Action, Chunk, Fail }

    public enum ActionKind { Open, Reply, Forward, Restore }

    public sealed class PageMessage
    {
        public PageKind Kind;
        public ActionKind Action;
        public string Tenant = "";
        public long[] Messages = new long[0];
        public int Request;
        public int Seq;
        public byte[] Data = new byte[0];
        public bool Last;
        public string Code = "";
    }

    public static class Protocol
    {
        public const int Version = 1;
        /// <summary>Octets d'un morceau, comme dans la page.</summary>
        public const int Chunk = 384 * 1024;
        public const long MaxMessage = 256L * 1024 * 1024;
        public const int MaxSelection = 500;
        private const int MaxBase64 = (Chunk + 2) / 3 * 4;
        private const int MaxJson = MaxBase64 + 4096;

        private static readonly Regex Tenant = new Regex(@"^[A-Za-z0-9-]{1,64}\z", RegexOptions.CultureInvariant);
        private static readonly string[] FailCodes = { "busy", "unauthorized", "not_found", "too_large", "failed" };

        // Remplis par le sérialiseur, que le compilateur ne voit pas.
#pragma warning disable CS0649
        [DataContract]
        private sealed class Incoming
        {
            [DataMember(Name = "type")] public string? Type;
            [DataMember(Name = "v")] public int V;
            [DataMember(Name = "action")] public string? Action;
            [DataMember(Name = "tenant")] public string? Tenant;
            [DataMember(Name = "messages")] public long[]? Messages;
            [DataMember(Name = "request")] public int Request;
            [DataMember(Name = "seq")] public int Seq;
            [DataMember(Name = "data")] public string? Data;
            [DataMember(Name = "last")] public bool Last;
            [DataMember(Name = "code")] public string? Code;
        }
#pragma warning restore CS0649

        public static bool TryParse(string? json, out PageMessage message)
        {
            message = new PageMessage();
            if (json == null || json.Length > MaxJson || !json.StartsWith("{", StringComparison.Ordinal)) return false;
            Incoming? raw;
            try
            {
                using (var stream = new MemoryStream(Encoding.UTF8.GetBytes(json)))
                    raw = (Incoming?)new DataContractJsonSerializer(typeof(Incoming)).ReadObject(stream);
            }
            // Le sérialiseur lève des types divers selon la malformation : tous veulent dire « refusé ».
            catch (Exception)
            {
                return false;
            }
            if (raw == null || raw.V != Version) return false;
            switch (raw.Type)
            {
                case "arcmail.ready":
                    message.Kind = PageKind.Ready;
                    return true;
                case "arcmail.action":
                    message.Kind = PageKind.Action;
                    switch (raw.Action)
                    {
                        case "open": message.Action = ActionKind.Open; break;
                        case "reply": message.Action = ActionKind.Reply; break;
                        case "forward": message.Action = ActionKind.Forward; break;
                        case "restore": message.Action = ActionKind.Restore; break;
                        default: return false;
                    }
                    var ids = raw.Messages;
                    if (raw.Tenant == null || !Tenant.IsMatch(raw.Tenant) || ids == null) return false;
                    if (ids.Length < 1 || ids.Length > MaxSelection || ids.Any(id => id <= 0)) return false;
                    if (message.Action != ActionKind.Restore && ids.Length != 1) return false;
                    message.Tenant = raw.Tenant;
                    message.Messages = ids.Distinct().ToArray();
                    return true;
                case "arcmail.chunk":
                    message.Kind = PageKind.Chunk;
                    if (raw.Request <= 0 || raw.Seq < 0 || raw.Data == null || raw.Data.Length > MaxBase64) return false;
                    try { message.Data = Convert.FromBase64String(raw.Data); }
                    catch (FormatException) { return false; }
                    message.Request = raw.Request;
                    message.Seq = raw.Seq;
                    message.Last = raw.Last;
                    return true;
                case "arcmail.fail":
                    message.Kind = PageKind.Fail;
                    if (raw.Request <= 0) return false;
                    message.Request = raw.Request;
                    message.Code = FailCodes.Contains(raw.Code) ? raw.Code! : "failed";
                    return true;
                default:
                    return false;
            }
        }

        public static string ActionName(ActionKind action) => action.ToString().ToLowerInvariant();

        public static string Hello() => Write("hello");

        public static string Fetch(int request, string tenant, long message) =>
            Write("fetch", ("request", request), ("tenant", tenant), ("message", message));

        public static string Next(int request) => Write("next", ("request", request));

        public static string Cancel(int request) => Write("cancel", ("request", request));

        public static string Result(ActionKind action, int done, int total, string? code) =>
            Write("result", ("action", ActionName(action)), ("done", done), ("total", total), ("code", code));

        /// <param name="view">browse, search ou advanced</param>
        public static string Navigate(string view, string? query) => Write("navigate", ("view", view), ("q", query));

        private static string Write(string type, params (string Name, object? Value)[] fields)
        {
            var json = new StringBuilder("{\"v\":").Append(Version).Append(",\"type\":");
            Quote(json, "arcmail." + type);
            foreach (var (name, value) in fields)
            {
                if (value == null) continue;
                json.Append(",\"").Append(name).Append("\":");
                if (value is string text) Quote(json, text);
                else json.Append(Convert.ToInt64(value).ToString(System.Globalization.CultureInfo.InvariantCulture));
            }
            return json.Append('}').ToString();
        }

        internal static void Quote(StringBuilder json, string text)
        {
            json.Append('"');
            foreach (var c in text)
            {
                if (c == '"' || c == '\\') json.Append('\\').Append(c);
                else if (c < 0x20 || char.IsSurrogate(c) || c == '\u2028' || c == '\u2029')
                    json.Append("\\u").Append(((int)c).ToString("x4", System.Globalization.CultureInfo.InvariantCulture));
                else json.Append(c);
            }
            json.Append('"');
        }
    }
}
