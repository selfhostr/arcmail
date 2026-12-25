// L'adresse du serveur : ce qu'on accepte d'écrire, l'origine qu'elle désigne et le choix entre la stratégie de
// groupe et le réglage de l'utilisateur.
using System;

namespace Arcmail.Outlook.Core
{
    public sealed class ServerAddress
    {
        private ServerAddress(Uri root) => Root = root;

        public Uri Root { get; }

        /// <summary>Vrai si mot de passe et mails partent en clair vers une autre machine.</summary>
        public bool Cleartext => Root.Scheme == Uri.UriSchemeHttp && !Root.IsLoopback;

        public const string CleartextWarning = "Non chiffré : mot de passe et mails passent en clair.";

        public override string ToString() => Root.GetLeftPart(UriPartial.Authority);

        /// <summary>`arcmail:8484` vaut `https://arcmail:8484` : le clair se demande en l'écrivant. Ni identifiant, ni chemin, ni paramètres.</summary>
        public static bool TryParse(string? input, out ServerAddress? address)
        {
            address = null;
            var text = input?.Trim();
            if (string.IsNullOrEmpty(text) || text!.Length > 512 || text.IndexOf('\\') >= 0) return false;
            if (text.IndexOf("://", StringComparison.Ordinal) < 0) text = "https://" + text;
            if (!Uri.TryCreate(text, UriKind.Absolute, out var uri)) return false;
            if (uri.Scheme != Uri.UriSchemeHttp && uri.Scheme != Uri.UriSchemeHttps) return false;
            if (uri.UserInfo.Length > 0 || uri.Host.Length == 0) return false;
            if (uri.AbsolutePath != "/" || uri.Query.Length > 0 || uri.Fragment.Length > 0) return false;
            address = new ServerAddress(uri);
            return true;
        }

        /// <summary>Vrai seulement pour une page de cette origine : schéma, hôte et port.</summary>
        public bool Owns(string? url) =>
            Uri.TryCreate(url, UriKind.Absolute, out var uri)
            && uri.Scheme == Root.Scheme
            && uri.Port == Root.Port
            && uri.UserInfo.Length == 0
            && string.Equals(uri.IdnHost, Root.IdnHost, StringComparison.OrdinalIgnoreCase);

        /// <summary>Ce qui peut être confié au navigateur de Windows (liens d'un mail).</summary>
        public static bool CanOpenOutside(string? url) =>
            Uri.TryCreate(url, UriKind.Absolute, out var uri)
            && (uri.Scheme == Uri.UriSchemeHttp || uri.Scheme == Uri.UriSchemeHttps || uri.Scheme == Uri.UriSchemeMailto);
    }

    public sealed class ServerChoice
    {
        public ServerAddress? Address;
        /// <summary>Posé par stratégie de groupe : l'utilisateur ne le change pas.</summary>
        public bool Locked;

        /// <summary>
        /// La stratégie de l'ordinateur, puis celle de l'utilisateur, puis son réglage. Une stratégie illisible ne
        /// laisse pas la main au réglage : une faute de frappe de l'administrateur doit se voir.
        /// </summary>
        public static ServerChoice Pick(string? machinePolicy, string? userPolicy, string? userSetting)
        {
            var policy = !string.IsNullOrWhiteSpace(machinePolicy) ? machinePolicy : userPolicy;
            var locked = !string.IsNullOrWhiteSpace(policy);
            ServerAddress.TryParse(locked ? policy : userSetting, out var address);
            return new ServerChoice { Address = address, Locked = locked };
        }
    }
}
