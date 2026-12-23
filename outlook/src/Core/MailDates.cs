// Les dates d'un original, pour que le message remis dans Outlook garde la sienne : « envoyé » vient de `Date`,
// « reçu » du premier `Received` (celui du dernier serveur), à défaut de `Date`.
using System;
using System.Globalization;
using System.IO;
using System.Text;
using System.Text.RegularExpressions;

namespace Arcmail.Outlook.Core
{
    public sealed class MailDates
    {
        public DateTime? Sent;
        public DateTime? Received;

        private const int MaxHead = 256 * 1024;
        private static readonly Regex Stamp = new Regex(
            @"(\d{1,2})\s+(Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[a-z]*\s+(\d{2,4})\s+(\d{1,2}):(\d{2})(?::(\d{2}))?\s*([+-]\d{4}|[A-Z]{1,5})?",
            RegexOptions.IgnoreCase | RegexOptions.CultureInvariant);

        public static MailDates Read(Stream eml)
        {
            var head = new byte[MaxHead];
            var length = 0;
            for (int read; length < head.Length && (read = eml.Read(head, length, head.Length - length)) > 0;) length += read;
            // Les dates sont en ASCII : le jeu de caractères du reste n'importe pas.
            var text = Encoding.GetEncoding("ISO-8859-1").GetString(head, 0, length).Replace("\r\n", "\n");
            var end = text.IndexOf("\n\n", StringComparison.Ordinal);
            if (end >= 0) text = text.Substring(0, end);
            text = text.Replace("\n ", " ").Replace("\n\t", " ");

            string? date = null, received = null;
            foreach (var line in text.Split('\n'))
            {
                if (date == null && line.StartsWith("Date:", StringComparison.OrdinalIgnoreCase)) date = line.Substring(5);
                else if (received == null && line.StartsWith("Received:", StringComparison.OrdinalIgnoreCase))
                    received = line.Substring(line.LastIndexOf(';') + 1);
            }
            var sent = Parse(date);
            var got = Parse(received) ?? sent;
            return new MailDates { Sent = sent ?? got, Received = got };
        }

        /// <summary>Une date RFC 5322, en UTC ; `null` si elle ne se lit pas.</summary>
        public static DateTime? Parse(string? value)
        {
            if (value == null) return null;
            var m = Stamp.Match(value);
            if (!m.Success) return null;
            var month = "janfebmaraprmayjunjulaugsepoctnovdec".IndexOf(m.Groups[2].Value.ToLowerInvariant(), StringComparison.Ordinal) / 3 + 1;
            var year = int.Parse(m.Groups[3].Value, CultureInfo.InvariantCulture);
            if (m.Groups[3].Value.Length < 4) year += year < 50 ? 2000 : 1900;
            try
            {
                var local = new DateTime(year, month, Number(m, 1), Number(m, 4), Number(m, 5), Math.Min(59, Number(m, 6)), DateTimeKind.Utc);
                var utc = local - Offset(m.Groups[7].Value);
                // Outlook range des dates à partir de 1601 ; une date folle vaut mieux absente.
                return utc.Year >= 1970 && utc.Year <= 9000 ? utc : (DateTime?)null;
            }
            catch (ArgumentOutOfRangeException)
            {
                return null;
            }
        }

        private static int Number(Match m, int group) =>
            m.Groups[group].Success ? int.Parse(m.Groups[group].Value, CultureInfo.InvariantCulture) : 0;

        private static TimeSpan Offset(string zone)
        {
            if (zone.Length == 5 && (zone[0] == '+' || zone[0] == '-'))
            {
                var minutes = int.Parse(zone.Substring(1, 2), CultureInfo.InvariantCulture) * 60
                    + int.Parse(zone.Substring(3), CultureInfo.InvariantCulture);
                return TimeSpan.FromMinutes(zone[0] == '-' ? -minutes : minutes);
            }
            switch (zone.ToUpperInvariant())
            {
                case "EDT": return TimeSpan.FromHours(-4);
                case "EST": case "CDT": return TimeSpan.FromHours(-5);
                case "CST": case "MDT": return TimeSpan.FromHours(-6);
                case "MST": case "PDT": return TimeSpan.FromHours(-7);
                case "PST": return TimeSpan.FromHours(-8);
                default: return TimeSpan.Zero;
            }
        }
    }
}
