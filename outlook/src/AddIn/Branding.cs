// L'arche : l'icône des fenêtres, du ruban et du dossier de résultats.
using System.Drawing;
using System.Windows.Forms;

namespace Arcmail.Outlook
{
    internal static class Branding
    {
        public static Icon Icon(int size)
        {
            using (var stream = typeof(Branding).Assembly.GetManifestResourceStream("arcmail.ico")!)
                return new Icon(stream, size, size);
        }

        /// <summary>L'image telle qu'Office la prend (IPictureDisp).</summary>
        public static object RibbonImage()
        {
            using (var stream = typeof(Branding).Assembly.GetManifestResourceStream("arcmail-32.png")!)
                return Pictures.From(new Bitmap(stream));
        }

        public static object FolderImage() => Pictures.From(Icon(16).ToBitmap());

        // La conversion n'est offerte qu'aux héritiers d'AxHost.
        private sealed class Pictures : AxHost
        {
            private Pictures() : base("59EE46BA-677D-4d20-BF10-8D8067CB8B33") { }

            public static object From(Image image) => GetIPictureDispFromPicture(image);
        }
    }
}
