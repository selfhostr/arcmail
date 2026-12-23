// Le repli quand Outlook interdit les fichiers de données : la liste des résultats dans une fenêtre Windows.
using System;
using System.Drawing;
using System.Windows.Forms;
using Arcmail.Outlook.Core;

namespace Arcmail.Outlook
{
    internal sealed class ListResults : Form, IResults
    {
        private readonly ListView _list = new ListView { Dock = DockStyle.Fill, View = View.Details, FullRowSelect = true, HideSelection = false };
        private readonly Mailbox _mailbox;
        private readonly Log _log;

        public ListResults(object application, string temp, Log log)
        {
            _log = log;
            _mailbox = new Mailbox(application, temp, this);
            Text = "Arcmail — résultats";
            Icon = Branding.Icon(16);
            AutoScaleMode = AutoScaleMode.Dpi;
            Size = new Size(1000, 600);
            StartPosition = FormStartPosition.CenterScreen;
            _list.Columns.Add("De", 220);
            _list.Columns.Add("Objet", 560);
            _list.Columns.Add("Date", 160);
            _list.DoubleClick += (s, e) => Guard("ouverture", () =>
            {
                foreach (ListViewItem row in _list.SelectedItems) _mailbox.Show(ActionKind.Open, (string)row.Tag);
            });
            var restore = new Button { Text = "Remettre dans un dossier", Dock = DockStyle.Bottom, Height = 32 };
            restore.Click += (s, e) => Guard("remise", Restore);
            Controls.Add(_list);
            Controls.Add(restore);
        }

        private void Restore()
        {
            if (_list.SelectedItems.Count == 0) return;
            var folder = _mailbox.PickFolder();
            if (folder == null) return;
            foreach (ListViewItem row in _list.SelectedItems) _mailbox.Restore((string)row.Tag, folder);
        }

        private void Guard(string where, Action action)
        {
            try { action(); }
            catch (Exception e)
            {
                _log.Write(where, e);
                MessageBox.Show(this, "Outlook a refusé l’opération.", "Arcmail", MessageBoxButtons.OK, MessageBoxIcon.Warning);
            }
        }

        public void Reveal()
        {
            Show();
            Activate();
        }

        public void Clear()
        {
            foreach (ListViewItem row in _list.Items) TempFiles.Delete((string)row.Tag);
            _list.Items.Clear();
        }

        public void Add(Ready ready)
        {
            var hit = ready.Hit;
            var from = hit.From != null && hit.From.Length > 0 ? hit.From[0].Name ?? hit.From[0].Address ?? "" : "";
            var date = DateTimeOffset.TryParse(hit.Date, out var at) ? at.LocalDateTime.ToString("g") : "";
            _list.Items.Add(new ListViewItem(new[] { from, hit.Subject ?? "", date }) { Tag = ready.Path });
        }

        protected override void OnFormClosing(FormClosingEventArgs e)
        {
            if (e.CloseReason == CloseReason.UserClosing)
            {
                e.Cancel = true;
                Hide();
            }
            base.OnFormClosing(e);
        }
    }
}
