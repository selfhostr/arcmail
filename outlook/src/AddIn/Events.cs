// La fermeture d'Outlook. Il ne prévient plus ses compléments quand il s'arrête (OnBeginShutdown n'est pas
// appelé) : il faut écouter ses évènements. Identifiants repris de Microsoft.Office.Interop.Outlook.
using System;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
using Arcmail.Outlook.Core;

namespace Arcmail.Outlook
{
    [ComVisible(true), Guid("0006302C-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIDispatch)]
    public interface IApplicationQuit
    {
        [DispId(0xF007)] void Quit();
    }

    [ComVisible(true), Guid("0006300F-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIDispatch)]
    public interface IExplorerClose
    {
        [DispId(0xF008)] void Close();
    }

    [ComVisible(true), ClassInterface(ClassInterfaceType.None)]
    public sealed class QuitSink : IApplicationQuit
    {
        private readonly Action _quit;
        public QuitSink(Action quit) => _quit = quit;
        public void Quit() => _quit();
    }

    [ComVisible(true), ClassInterface(ClassInterfaceType.None)]
    public sealed class CloseSink : IExplorerClose
    {
        private readonly Action _close;
        public CloseSink(Action close) => _close = close;
        public void Close() => _close();
    }

    internal static class Events
    {
        /// <summary>Abonne `sink` à la source ; le résultat retient l'abonnement.</summary>
        public static object? Listen(object source, Type events, object sink, Log log)
        {
            try
            {
                var container = (IConnectionPointContainer)source;
                var iid = events.GUID;
                container.FindConnectionPoint(ref iid, out var point);
                point!.Advise(sink, out _);
                return point;
            }
            catch (Exception e)
            {
                log.Write("écoute d'Outlook " + events.Name, e);
                return null;
            }
        }
    }
}
