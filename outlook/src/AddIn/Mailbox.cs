// Ce que le complément fait dans Outlook, par le modèle objet en liaison tardive (aucune bibliothèque d'Office).
using System;
using System.Runtime.InteropServices;
using System.Windows.Forms;
using Arcmail.Outlook.Core;

namespace Arcmail.Outlook
{
    internal sealed class Mailbox : IMailbox
    {
        private const int MailItem = 0, MsgUnicode = 9, Discard = 1;

        private readonly dynamic _application;
        private readonly string _temp;
        private readonly Form _window;

        public Mailbox(object application, string temp, Form window)
        {
            _application = application;
            _temp = temp;
            _window = window;
        }

        public object? PickFolder()
        {
            // Sans cela, la boîte de choix d'Outlook peut s'ouvrir derrière la fenêtre Arcmail.
            dynamic explorer = _application.ActiveExplorer();
            explorer?.Activate();
            try
            {
                dynamic session = _application.Session;
                while (true)
                {
                    dynamic folder = session.PickFolder();
                    if (folder == null) return null;
                    if ((int)folder.DefaultItemType == MailItem) return folder;
                    MessageBox.Show("Choisissez un dossier de courrier.", "Arcmail", MessageBoxButtons.OK, MessageBoxIcon.Information);
                }
            }
            finally
            {
                _window.Activate();
            }
        }

        /// <summary>
        /// Le message est bâti en mémoire, enregistré en .msg puis abandonné : rien n'entre dans la boîte. Outlook
        /// ouvre le .msg en lecture, d'où l'on répond ou transfère.
        /// </summary>
        public void Show(ActionKind action, string emlPath)
        {
            var path = TempFiles.New(_temp, "msg");
            dynamic draft = _application.CreateItem(MailItem);
            try
            {
                Mapi.Fill((object)draft.MAPIOBJECT, emlPath);
                draft.SaveAs(path, MsgUnicode);
            }
            finally
            {
                draft.Close(Discard);
                Marshal.ReleaseComObject((object)draft);
            }

            dynamic item = _application.Session.OpenSharedItem(path);
            if (action == ActionKind.Open)
            {
                item.Display(false);
                item.GetInspector.Activate();
                return;
            }
            dynamic answer = action == ActionKind.Reply ? item.Reply() : item.Forward();
            answer.Display(false);
            answer.GetInspector.Activate();
            item.Close(Discard);
        }

        public void Restore(string emlPath, object folder)
        {
            var target = (IMapiFolder)(object)((dynamic)folder).MAPIOBJECT;
            Marshal.ThrowExceptionForHR(target.CreateMessage(IntPtr.Zero, 0, out var message));
            try
            {
                // Rien n'est dans le dossier avant SaveChanges : un échec de conversion n'y laisse rien.
                Mapi.Fill(message, emlPath);
                Marshal.ThrowExceptionForHR(((IMapiProp)message).SaveChanges(0));
            }
            finally
            {
                Marshal.ReleaseComObject(message);
            }
        }
    }
}
