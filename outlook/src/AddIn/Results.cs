// Là où les résultats arrivent : un magasin « Arcmail » (PST) dans la colonne des dossiers, où ils sont de vrais
// messages. Tout ce qui efface passe par le registre (Core/Ledger.cs) : seul ce que nous avons mis, resté tel
// quel, dans ce magasin-là.
using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using Arcmail.Outlook.Core;

namespace Arcmail.Outlook
{
    internal interface IResults
    {
        /// <summary>Amène la personne devant les résultats.</summary>
        void Reveal();
        /// <summary>Retire les résultats précédents.</summary>
        void Clear();
        /// <summary>Range un original complet ; le fichier appartient désormais à la destination.</summary>
        void Add(Ready ready);
    }

    internal sealed class StoreResults : IResults
    {
        private const string FolderName = "Résultats de recherche";
        private const string Mark = "http://schemas.microsoft.com/mapi/string/{6F1D2B9A-0C54-4E7F-9C3B-7A55E3D1B204}/ArcmailResult";
        private const int UnicodeStore = 2, MailFolder = 6, DeletedItems = 3;

        private readonly dynamic _application;
        private readonly string _path;
        private readonly Log _log;
        private readonly Ledger _ledger;
        private dynamic? _store;

        public StoreResults(object application, string data, Log log)
        {
            _application = application;
            _path = Path.Combine(data, "Arcmail.pst");
            _log = log;
            _ledger = new Ledger(Path.Combine(data, "resultats.registre"));
        }

        public bool Exists => File.Exists(_path);

        private dynamic? Mounted()
        {
            foreach (dynamic store in _application.Session.Stores)
            {
                string? file = null;
                try { file = (string?)store.FilePath; }
                catch (Exception e) { _log.Write("magasin sans chemin", e); }
                if (string.Equals(file, _path, StringComparison.OrdinalIgnoreCase)) return store;
            }
            return null;
        }

        /// <summary>Monte le magasin, en le créant au besoin. Lève si Outlook interdit les PST.</summary>
        public void Open()
        {
            _store = Mounted();
            if (_store == null)
            {
                Directory.CreateDirectory(Path.GetDirectoryName(_path)!);
                _log.Write("magasin Arcmail : ajout");
                _application.Session.AddStoreEx(_path, UnicodeStore);
                _store = Mounted() ?? throw new COMException("magasin ajouté mais introuvable");
                _log.Write("magasin Arcmail monté");
            }
            dynamic root = _store!.GetRootFolder();
            if ((string)root.Name != "Arcmail") root.Name = "Arcmail";
            dynamic results = Folder();
            // L'icône n'est pas gardée par Outlook : à reposer à chaque ouverture. Sans elle, rien ne manque.
            try { results.SetCustomIcon(Branding.FolderImage()); }
            catch (Exception e) { _log.Write("icône du dossier", e); }
        }

        private dynamic Folder()
        {
            if (_store == null) Open();
            dynamic folders = _store!.GetRootFolder().Folders;
            foreach (dynamic folder in folders)
                if ((string)folder.Name == FolderName) return folder;
            return folders.Add(FolderName, MailFolder);
        }

        private string StoreId => _store == null ? "" : (string)_store.StoreID;

        public void Reveal()
        {
            Open();
            dynamic explorer = _application.ActiveExplorer();
            if (explorer != null) explorer.CurrentFolder = Folder();
        }

        public void Add(Ready ready)
        {
            try
            {
                if (_store == null) Open();
                var folder = (IMapiFolder)(object)Folder().MAPIOBJECT;
                string id;
                Marshal.ThrowExceptionForHR(folder.CreateMessage(IntPtr.Zero, 0, out var message));
                try
                {
                    // Rien n'est dans le dossier avant SaveChanges : un message n'y apparaît qu'entier.
                    Mapi.Fill(message, ready.Path);
                    var props = (IMapiProp)message;
                    // KEEP_OPEN_READWRITE, pour lire l'identifiant ensuite.
                    Marshal.ThrowExceptionForHR(props.SaveChanges(2));
                    id = Mapi.Identifier(props);
                }
                finally
                {
                    Marshal.ReleaseComObject(message);
                }
                Sign(id);
            }
            finally
            {
                TempFiles.Delete(ready.Path);
            }
        }

        /// <summary>Notre marque sur le message, et son état noté. Un échec le laisse là : jamais effacé.</summary>
        private void Sign(string id)
        {
            try
            {
                dynamic item = _application.Session.GetItemFromID(id, StoreId);
                item.PropertyAccessor.SetProperty(Mark, "1");
                item.Save();
                Marshal.ReleaseComObject((object)item);
                // Relu : la date de modification est celle que le magasin a enregistrée.
                item = _application.Session.GetItemFromID(id, StoreId);
                _ledger.Add((string)item.EntryID, (DateTime)item.LastModificationTime);
                Marshal.ReleaseComObject((object)item);
            }
            catch (Exception e)
            {
                _log.Write("marque d'un résultat", e);
            }
        }

        public void Clear()
        {
            _store = Mounted();
            if (_store == null) return;
            var present = new List<string>();
            int removed = 0, kept = 0;
            dynamic items = Folder().Items;
            dynamic bin = _store!.GetDefaultFolder(DeletedItems);
            for (int i = (int)items.Count; i >= 1; i--)
            {
                try
                {
                    dynamic item = items[i];
                    var id = (string)item.EntryID;
                    var marked = false;
                    try { marked = (string)item.PropertyAccessor.GetProperty(Mark) == "1"; }
                    catch (COMException) { }
                    if (_ledger.MayDelete(id, marked, (DateTime)item.LastModificationTime))
                    {
                        // Par les éléments supprimés du même magasin : de là, l'effacement est définitif.
                        item.Move(bin).Delete();
                        removed++;
                    }
                    else
                    {
                        present.Add(id);
                        kept++;
                    }
                    Marshal.ReleaseComObject((object)item);
                }
                catch (Exception e)
                {
                    _log.Write("retrait d'un résultat", e);
                    kept++;
                }
            }
            _ledger.Keep(present);
            _log.Write($"nettoyage : {removed} retiré(s), {kept} gardé(s)");
        }

        private static bool Empty(dynamic folder)
        {
            if ((int)folder.Items.Count != 0) return false;
            foreach (dynamic child in folder.Folders)
                if (!Empty((object)child)) return false;
            return true;
        }

        /// <summary>À la fermeture : retire les résultats, puis le magasin et son fichier s'il n'y reste rien.</summary>
        public void Discard()
        {
            _store = Mounted();
            if (_store == null) return;
            Clear();
            dynamic root = _store!.GetRootFolder();
            if (!Empty((object)root))
            {
                _log.Write("magasin gardé : il contient autre chose que nos résultats");
                return;
            }
            _application.Session.RemoveStore(root);
            _store = null;
            // Outlook peut tenir le fichier encore un instant : il resservira, vide.
            TempFiles.Delete(_path);
            _log.Write("magasin Arcmail retiré");
        }

        /// <summary>Les messages choisis dans la liste qui sont dans notre magasin.</summary>
        public List<object> Selected()
        {
            var chosen = new List<object>();
            _store = Mounted();
            dynamic explorer = _application.ActiveExplorer();
            if (_store == null || explorer == null) return chosen;
            foreach (dynamic item in explorer!.Selection)
                if ((string)item.Parent.StoreID == StoreId) chosen.Add((object)item);
            return chosen;
        }
    }
}
