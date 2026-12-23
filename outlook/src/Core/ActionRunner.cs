// Le déroulé d'une action : demander à la page les messages un par un, les écrire, les confier à Outlook, rendre
// compte. Rien ici ne connaît Outlook ni WebView2 : les essais le jouent avec des doublures. Un seul fil.
using System;
using System.IO;

namespace Arcmail.Outlook.Core
{
    public interface IMailbox
    {
        /// <summary>Le dossier choisi ; `null` si l'utilisateur renonce.</summary>
        object? PickFolder();
        /// <summary>Ouvrir, répondre ou transférer, sans rien ranger dans la boîte.</summary>
        void Show(ActionKind action, string emlPath);
        void Restore(string emlPath, object folder);
    }

    public sealed class ActionRunner
    {
        private readonly Action<string> _send;
        private readonly Action<Action> _later;
        private readonly IMailbox _mailbox;
        private readonly string _temp;
        private readonly Action<string, Exception?> _log;

        private Job? _job;
        private int _request;

        private sealed class Job
        {
            public ActionKind Action;
            public string Tenant = "";
            public long[] Messages = new long[0];
            public object? Folder;
            public int At, Done, Seq;
            public long Size;
            public string? Code, Path;
            public FileStream? File;
            /// <summary>Le transfert attendu ; 0 quand aucun n'est ouvert.</summary>
            public int Request;
        }

        /// <param name="send">envoie un message JSON à la page</param>
        /// <param name="later">remet à plus tard, hors de l'évènement WebView2 en cours : une fenêtre modale d'Outlook
        /// ouverte dedans bloquerait la vue</param>
        public ActionRunner(Action<string> send, Action<Action> later, IMailbox mailbox, string tempDirectory, Action<string, Exception?> log)
        {
            _send = send;
            _later = later;
            _mailbox = mailbox;
            _temp = tempDirectory;
            _log = log;
        }

        public bool Busy => _job != null;

        public void Handle(PageMessage message)
        {
            switch (message.Kind)
            {
                case PageKind.Action: Start(message); break;
                case PageKind.Chunk: Receive(message); break;
                case PageKind.Fail: Failed(message); break;
            }
        }

        /// <summary>La page a changé ou la fenêtre se ferme : plus rien n'est attendu.</summary>
        public void Abort()
        {
            var job = _job;
            _job = null;
            if (job == null) return;
            if (job.Request != 0) _send(Protocol.Cancel(job.Request));
            Drop(job);
        }

        private void Start(PageMessage message)
        {
            if (_job != null)
            {
                _send(Protocol.Result(message.Action, 0, message.Messages.Length, "busy"));
                return;
            }
            var job = new Job { Action = message.Action, Tenant = message.Tenant, Messages = message.Messages };
            _job = job;
            _later(() =>
            {
                if (_job != job) return;
                if (job.Action == ActionKind.Restore)
                {
                    try { job.Folder = _mailbox.PickFolder(); }
                    catch (Exception e)
                    {
                        _log("choix du dossier", e);
                        job.Code = "outlook";
                    }
                    // Le choix d'un dossier est modal : la page a pu changer entre-temps.
                    if (_job != job) return;
                    if (job.Folder == null)
                    {
                        job.Code ??= "cancelled";
                        Finish(job);
                        return;
                    }
                }
                Ask(job);
            });
        }

        private void Ask(Job job)
        {
            if (job.At >= job.Messages.Length)
            {
                Finish(job);
                return;
            }
            try
            {
                job.Path = TempFiles.New(_temp, "eml");
                job.File = new FileStream(job.Path, FileMode.CreateNew, FileAccess.Write, FileShare.None);
            }
            catch (Exception e)
            {
                _log("fichier passager", e);
                job.Code ??= "failed";
                Finish(job);
                return;
            }
            job.Seq = 0;
            job.Size = 0;
            job.Request = ++_request;
            _send(Protocol.Fetch(job.Request, job.Tenant, job.Messages[job.At]));
        }

        private void Receive(PageMessage chunk)
        {
            var job = _job;
            // Un morceau d'un transfert abandonné : ignoré.
            if (job?.File == null || chunk.Request != job.Request) return;
            job.Size += chunk.Data.Length;
            if (chunk.Seq != job.Seq || job.Size > Protocol.MaxMessage || (chunk.Data.Length == 0 && !chunk.Last))
            {
                GiveUp(job, job.Size > Protocol.MaxMessage ? "too_large" : "failed", true);
                return;
            }
            job.Seq++;
            try
            {
                job.File.Write(chunk.Data, 0, chunk.Data.Length);
                if (chunk.Last) job.File.Dispose();
            }
            catch (IOException e)
            {
                _log("écriture du message reçu", e);
                GiveUp(job, "failed", true);
                return;
            }
            if (!chunk.Last)
            {
                _send(Protocol.Next(job.Request));
                return;
            }
            var path = job.Path!;
            job.File = null;
            job.Path = null;
            job.Request = 0;
            _later(() => Deliver(job, path));
        }

        private void Deliver(Job job, string path)
        {
            try
            {
                if (_job != job) return;
                if (job.Action == ActionKind.Restore) _mailbox.Restore(path, job.Folder!);
                else _mailbox.Show(job.Action, path);
                job.Done++;
            }
            catch (Exception e)
            {
                _log("remise à Outlook", e);
                job.Code ??= "outlook";
            }
            finally
            {
                TempFiles.Delete(path);
            }
            if (_job != job) return;
            job.At++;
            Ask(job);
        }

        private void Failed(PageMessage message)
        {
            var job = _job;
            if (job == null || job.Request == 0 || message.Request != job.Request) return;
            GiveUp(job, message.Code, false);
        }

        /// <summary>Un message manqué n'arrête pas les autres, sauf quand la session est finie.</summary>
        private void GiveUp(Job job, string code, bool tellPage)
        {
            if (tellPage) _send(Protocol.Cancel(job.Request));
            Drop(job);
            job.Code ??= code;
            job.At = code == "unauthorized" ? job.Messages.Length : job.At + 1;
            Ask(job);
        }

        private static void Drop(Job job)
        {
            job.Request = 0;
            job.File?.Dispose();
            job.File = null;
            if (job.Path != null) TempFiles.Delete(job.Path);
            job.Path = null;
        }

        private void Finish(Job job)
        {
            _job = null;
            _send(Protocol.Result(job.Action, job.Done, job.Messages.Length, job.Code));
        }
    }
}
