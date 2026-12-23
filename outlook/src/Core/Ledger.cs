// Ce que le complément a mis dans son magasin, et dans quel état : le nettoyage n'efface que cela. Un message
// est à nous s'il porte notre marque, si son identifiant est dans ce registre, et s'il n'a pas changé depuis.
// Au moindre doute, il reste.
using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Text.RegularExpressions;

namespace Arcmail.Outlook.Core
{
    public sealed class Ledger
    {
        private static readonly Regex Entry = new Regex(@"^[0-9A-Fa-f]{2,1024}\z", RegexOptions.CultureInvariant);

        private readonly string _path;
        private readonly Dictionary<string, long> _items = new Dictionary<string, long>(StringComparer.OrdinalIgnoreCase);

        public Ledger(string path)
        {
            _path = path;
            if (!File.Exists(path)) return;
            foreach (var line in File.ReadAllLines(path))
            {
                var parts = line.Split(' ');
                if (parts.Length == 2 && Entry.IsMatch(parts[0])
                    && long.TryParse(parts[1], NumberStyles.None, CultureInfo.InvariantCulture, out var modified))
                    _items[parts[0]] = modified;
            }
        }

        public int Count => _items.Count;

        public void Add(string entryId, DateTime modified)
        {
            if (!Entry.IsMatch(entryId)) return;
            _items[entryId] = modified.Ticks;
            Directory.CreateDirectory(Path.GetDirectoryName(Path.GetFullPath(_path))!);
            File.AppendAllText(_path, entryId + " " + modified.Ticks.ToString(CultureInfo.InvariantCulture) + "\n");
        }

        public bool MayDelete(string entryId, bool marked, DateTime modified) =>
            marked && _items.TryGetValue(entryId, out var was) && was == modified.Ticks;

        /// <summary>Oublie ce qui n'est plus dans le magasin (effacé, ou sorti par l'utilisateur).</summary>
        public void Keep(IEnumerable<string> present)
        {
            var here = new HashSet<string>(present, StringComparer.OrdinalIgnoreCase);
            foreach (var gone in _items.Keys.Where(k => !here.Contains(k)).ToArray()) _items.Remove(gone);
            Directory.CreateDirectory(Path.GetDirectoryName(Path.GetFullPath(_path))!);
            File.WriteAllLines(_path, _items.Select(i => i.Key + " " + i.Value.ToString(CultureInfo.InvariantCulture)));
        }
    }
}
