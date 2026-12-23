// Les fichiers passagers (l'original reçu, le .msg qu'Outlook ouvre) et le journal local. Les noms sont tirés au
// sort : rien d'un mail, ni son objet ni son expéditeur, ne devient un nom de fichier.
using System;
using System.IO;
using System.Text;
using System.Text.RegularExpressions;

namespace Arcmail.Outlook.Core
{
    public static class TempFiles
    {
        private static readonly Regex Ours = new Regex(@"^arcmail-[0-9a-f]{32}\.(eml|msg)\z", RegexOptions.CultureInvariant);

        public static string New(string directory, string extension)
        {
            Directory.CreateDirectory(directory);
            return Path.Combine(directory, "arcmail-" + Guid.NewGuid().ToString("N") + "." + extension);
        }

        /// <summary>N'efface que les nôtres ; un fichier encore ouvert par Outlook reste jusqu'à la fois suivante.</summary>
        public static void Purge(string directory)
        {
            if (!Directory.Exists(directory)) return;
            foreach (var path in Directory.GetFiles(directory))
                if (Ours.IsMatch(Path.GetFileName(path))) Delete(path);
        }

        public static void Delete(string path)
        {
            try { File.Delete(path); }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
    }

    public sealed class Log
    {
        private const long Max = 1024 * 1024;
        private readonly string _path;

        public Log(string path) => _path = path;

        /// <summary>
        /// Le type, le code et la pile d'une erreur, jamais son message : celui d'Outlook peut citer un objet ou
        /// une adresse.
        /// </summary>
        public static string Format(DateTime at, string where, Exception? error)
        {
            var line = new StringBuilder(at.ToString("yyyy-MM-ddTHH:mm:ssZ", System.Globalization.CultureInfo.InvariantCulture))
                .Append(' ').Append(where);
            for (var e = error; e != null; e = e.InnerException)
                line.Append("\n  ").Append(e.GetType().FullName).Append(" 0x").Append(e.HResult.ToString("x8"))
                    .Append('\n').Append(e.StackTrace);
            return line.Append('\n').ToString();
        }

        /// <summary>Ne lève jamais : un journal qui ne s'écrit pas ne doit pas faire tomber Outlook.</summary>
        public void Write(string where, Exception? error = null)
        {
            try
            {
                Directory.CreateDirectory(Path.GetDirectoryName(_path)!);
                var file = new FileInfo(_path);
                if (file.Exists && file.Length > Max)
                {
                    File.Delete(_path + ".1");
                    File.Move(_path, _path + ".1");
                }
                File.AppendAllText(_path, Format(DateTime.UtcNow, where, error));
            }
            catch (Exception) { }
        }
    }
}
