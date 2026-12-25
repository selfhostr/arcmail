// La petite fenêtre de l'adresse du serveur, au premier lancement ou depuis le ruban.
using System.Drawing;
using System.Windows.Forms;
using Arcmail.Outlook.Core;

namespace Arcmail.Outlook
{
    internal static class SettingsDialog
    {
        /// <summary>Vrai quand une adresse vient d'être enregistrée.</summary>
        public static bool Ask()
        {
            var choice = Config.Server();
            if (choice.Locked)
            {
                MessageBox.Show(choice.Address != null
                        ? "Adresse fixée par votre administrateur :\n" + choice.Address
                            + (choice.Address.Cleartext ? "\n\n" + ServerAddress.CleartextWarning : "")
                        : "L’adresse fixée par votre administrateur est mal écrite.\nPrévenez-le.",
                    "Arcmail", MessageBoxButtons.OK, choice.Address != null && !choice.Address.Cleartext ? MessageBoxIcon.Information : MessageBoxIcon.Warning);
                return false;
            }
            using (var form = new Form
            {
                Text = "Arcmail",
                Icon = Branding.Icon(16),
                ClientSize = new Size(420, 160),
                FormBorderStyle = FormBorderStyle.FixedDialog,
                StartPosition = FormStartPosition.CenterScreen,
                MaximizeBox = false,
                MinimizeBox = false,
                AutoScaleMode = AutoScaleMode.Dpi,
                Font = SystemFonts.MessageBoxFont,
            })
            {
                var label = new Label { Text = "Adresse du serveur Arcmail", AutoSize = true, Location = new Point(12, 12) };
                var box = new TextBox { Location = new Point(12, 36), Width = 396, Text = choice.Address?.ToString() ?? "https://" };
                var keep = new CheckBox { Text = "Garder les résultats à la fermeture d’Outlook", AutoSize = true, Location = new Point(12, 88), Checked = Config.KeepResults() };
                var ok = new Button { Text = "Enregistrer", Location = new Point(228, 122), Width = 96, DialogResult = DialogResult.OK };
                var cancel = new Button { Text = "Annuler", Location = new Point(332, 122), Width = 76, DialogResult = DialogResult.Cancel };
                var warning = new Label { Text = ServerAddress.CleartextWarning, AutoSize = true, ForeColor = Color.Firebrick, Location = new Point(12, 64) };
                void Warn() => warning.Visible = ServerAddress.TryParse(box.Text, out var typed) && typed!.Cleartext;
                box.TextChanged += (s, e) => Warn();
                Warn();
                form.Controls.AddRange(new Control[] { label, box, warning, keep, ok, cancel });
                form.AcceptButton = ok;
                form.CancelButton = cancel;
                while (form.ShowDialog() == DialogResult.OK)
                {
                    if (ServerAddress.TryParse(box.Text, out var address))
                    {
                        Config.Save(address!);
                        Config.SaveKeepResults(keep.Checked);
                        return true;
                    }
                    MessageBox.Show(form, "Adresse refusée. Exemple : https://archives.example.ch", "Arcmail", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                }
                return false;
            }
        }
    }
}
