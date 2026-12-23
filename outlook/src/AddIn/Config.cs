// L'adresse du serveur dans le registre : la stratégie de groupe (`Software\Policies\Arcmail\Outlook`,
// ordinateur ou utilisateur) l'emporte sur le réglage de l'utilisateur.
using Arcmail.Outlook.Core;
using Microsoft.Win32;

namespace Arcmail.Outlook
{
    internal static class Config
    {
        private const string Policy = @"Software\Policies\Arcmail\Outlook";
        private const string User = @"Software\Arcmail\Outlook";
        private const string Value = "ServerUrl";

        public static ServerChoice Server() =>
            ServerChoice.Pick(Read(RegistryHive.LocalMachine, Policy), Read(RegistryHive.CurrentUser, Policy), Read(RegistryHive.CurrentUser, User));

        private static string? Read(RegistryHive hive, string path)
        {
            // La vue 64 bits, pour qu'un Outlook 32 bits lise la même clé.
            using (var root = RegistryKey.OpenBaseKey(hive, RegistryView.Registry64))
            using (var key = root.OpenSubKey(path))
                return key?.GetValue(Value) as string;
        }

        /// <summary>Garder les résultats à la fermeture d'Outlook. Non, sauf choix de la personne.</summary>
        public static bool KeepResults()
        {
            using (var key = Registry.CurrentUser.OpenSubKey(User))
                return key?.GetValue("KeepResults") is int value && value == 1;
        }

        public static void SaveKeepResults(bool keep)
        {
            using (var key = Registry.CurrentUser.CreateSubKey(User))
                key.SetValue("KeepResults", keep ? 1 : 0, RegistryValueKind.DWord);
        }

        /// <summary>Le client où cette personne cherche.</summary>
        public static string? Tenant()
        {
            using (var key = Registry.CurrentUser.OpenSubKey(User))
                return key?.GetValue("Tenant") as string;
        }

        public static void SaveTenant(string tenant)
        {
            using (var key = Registry.CurrentUser.CreateSubKey(User))
                key.SetValue("Tenant", tenant);
        }

        public static void Save(ServerAddress address)
        {
            using (var key = Registry.CurrentUser.CreateSubKey(User))
                key.SetValue(Value, address.ToString());
        }
    }
}
