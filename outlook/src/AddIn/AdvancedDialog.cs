// La recherche avancée, en fenêtre Windows. Le serveur n'a pas de filtre « objet » seul : les mots le couvrent.
using System;
using System.Drawing;
using System.Threading;
using System.Windows.Forms;
using Arcmail.Outlook.Core;

namespace Arcmail.Outlook
{
    internal sealed class AdvancedDialog : Form
    {
        private sealed class Scope
        {
            public string Label = "";
            public long? Archive, Folder;
            /// <summary>Une ligne qui dit quelque chose et ne se choisit pas.</summary>
            public bool Disabled;
            public override string ToString() => Label;
        }

        private readonly TextBox _words = new TextBox(), _from = new TextBox(), _to = new TextBox();
        private readonly DateTimePicker _since = Day(), _until = Day();
        private readonly CheckBox _attachment = new CheckBox { Text = "Avec pièce jointe", AutoSize = true };
        private readonly ComboBox _scope = new ComboBox { DropDownStyle = ComboBoxStyle.DropDownList, DrawMode = DrawMode.OwnerDrawFixed };
        private readonly ArchiveApi _api;
        private readonly string _tenant;
        private readonly Log _log;
        private int _row;

        private static DateTimePicker Day() => new DateTimePicker { Format = DateTimePickerFormat.Short, ShowCheckBox = true, Checked = false };

        private AdvancedDialog(ArchiveApi api, Tenant tenant, bool named, Log log)
        {
            _api = api;
            _tenant = tenant.Id;
            _log = log;
            Text = named ? "Arcmail — recherche avancée, " + tenant.Name : "Arcmail — recherche avancée";
            Icon = Branding.Icon(16);
            Font = SystemFonts.MessageBoxFont;
            AutoScaleDimensions = new SizeF(96, 96);
            AutoScaleMode = AutoScaleMode.Dpi;
            FormBorderStyle = FormBorderStyle.FixedDialog;
            MinimizeBox = MaximizeBox = false;
            StartPosition = FormStartPosition.CenterScreen;

            Row("Mots (objet et texte)", _words);
            Row("De", _from);
            Row("À", _to);
            Row("Depuis le", _since);
            Row("Jusqu’au", _until);
            Row("Dossier de l’archive", _scope);
            Row("", _attachment);

            var ok = new Button { Text = "Rechercher", DialogResult = DialogResult.OK, Size = new Size(110, 28) };
            var cancel = new Button { Text = "Annuler", DialogResult = DialogResult.Cancel, Size = new Size(90, 28) };
            var y = 16 + _row * 32 + 8;
            ok.Location = new Point(248, y);
            cancel.Location = new Point(366, y);
            Controls.Add(ok);
            Controls.Add(cancel);
            AcceptButton = ok;
            CancelButton = cancel;
            ClientSize = new Size(472, y + 44);
            _scope.DrawItem += DrawScope;
            _scope.SelectedIndexChanged += (s, e) =>
            {
                if (_scope.SelectedItem is Scope chosen && chosen.Disabled) _scope.SelectedIndex = 0;
            };
            Shown += (s, e) => LoadFolders();
        }

        private void Row(string label, Control input)
        {
            var y = 16 + _row++ * 32;
            Controls.Add(new Label { Text = label, Location = new Point(16, y + 4), AutoSize = true });
            input.Location = new Point(176, y);
            if (!(input is CheckBox)) input.Width = 280;
            Controls.Add(input);
        }

        private void DrawScope(object sender, DrawItemEventArgs e)
        {
            e.DrawBackground();
            if (e.Index >= 0 && _scope.Items[e.Index] is Scope scope)
            {
                var color = scope.Disabled ? SystemColors.GrayText : e.ForeColor;
                TextRenderer.DrawText(e.Graphics, scope.Label, e.Font, e.Bounds, color, TextFormatFlags.Left | TextFormatFlags.VerticalCenter);
            }
            e.DrawFocusRectangle();
        }

        private async void LoadFolders()
        {
            _scope.Items.Add(new Scope { Label = "Toute l’archive" });
            _scope.SelectedIndex = 0;
            try
            {
                foreach (var archive in await _api.Archives(_tenant, CancellationToken.None))
                {
                    var folders = await _api.Folders(_tenant, archive.Id, CancellationToken.None);
                    if (IsDisposed) return;
                    _scope.Items.Add(new Scope { Label = archive.Name, Archive = archive.Id });
                    foreach (var folder in folders)
                        if (folder.Path != null)
                            _scope.Items.Add(new Scope { Label = archive.Name + " / " + string.Join(" / ", folder.Path), Folder = folder.Id });
                }
            }
            catch (Exception e)
            {
                // La recherche reste possible sur toute l'archive.
                _log.Write("liste des dossiers", e);
                if (!IsDisposed) _scope.Items.Add(new Scope { Label = "Dossiers indisponibles", Disabled = true });
            }
        }

        /// <summary>La demande, ou `null` si la personne renonce.</summary>
        public static SearchQuery? Ask(ArchiveApi api, Tenant tenant, bool named, Log log)
        {
            using (var dialog = new AdvancedDialog(api, tenant, named, log))
            {
                if (dialog.ShowDialog() != DialogResult.OK) return null;
                var scope = dialog._scope.SelectedItem as Scope;
                return new SearchQuery
                {
                    Text = dialog._words.Text,
                    From = dialog._from.Text,
                    To = dialog._to.Text,
                    Since = dialog._since.Checked ? dialog._since.Value.Date : (DateTime?)null,
                    Until = dialog._until.Checked ? dialog._until.Value.Date : (DateTime?)null,
                    WithAttachment = dialog._attachment.Checked,
                    Archive = scope?.Archive,
                    Folder = scope?.Folder,
                };
            }
        }
    }
}
