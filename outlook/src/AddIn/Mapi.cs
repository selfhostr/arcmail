// Le peu de MAPI qu'il faut : convertir un original (MIME) en message, fixer ses drapeaux avant le premier
// enregistrement, créer un message dans un dossier. Les interfaces sont déclarées jusqu'à la dernière méthode
// appelée, dans l'ordre de mapidefs.h et de IConverterSession.
using System;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
using Arcmail.Outlook.Core;

namespace Arcmail.Outlook
{
    [ComImport, Guid("4b401570-b77b-11d0-9da5-00c04fd65685"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    internal interface IConverterSession
    {
        [PreserveSig] int SetAdrBook(IntPtr addressBook);
        [PreserveSig] int SetEncoding(int encoding);
        [PreserveSig] int PlaceHolder1();
        [PreserveSig] int MIMEToMAPI(IStream mime, IntPtr message, IntPtr sourceServer, uint flags);
    }

    [ComImport, Guid("00020303-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    internal interface IMapiProp
    {
        [PreserveSig] int GetLastError(int result, uint flags, out IntPtr error);
        [PreserveSig] int SaveChanges(uint flags);
        [PreserveSig] int GetProps(IntPtr tags, uint flags, out uint count, out IntPtr values);
        [PreserveSig] int GetPropList(uint flags, out IntPtr tags);
        [PreserveSig] int OpenProperty(uint tag, IntPtr iid, uint options, uint flags, out IntPtr value);
        [PreserveSig] int SetProps(uint count, IntPtr values, IntPtr problems);
    }

    [ComImport, Guid("0002030C-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    internal interface IMapiFolder
    {
        // IMAPIProp
        [PreserveSig] int GetLastError(int result, uint flags, out IntPtr error);
        [PreserveSig] int SaveChanges(uint flags);
        [PreserveSig] int GetProps(IntPtr tags, uint flags, out uint count, out IntPtr values);
        [PreserveSig] int GetPropList(uint flags, out IntPtr tags);
        [PreserveSig] int OpenProperty(uint tag, IntPtr iid, uint options, uint flags, out IntPtr value);
        [PreserveSig] int SetProps(uint count, IntPtr values, IntPtr problems);
        [PreserveSig] int DeleteProps(IntPtr tags, IntPtr problems);
        [PreserveSig] int CopyTo(uint excludedCount, IntPtr excluded, IntPtr excludedProps, IntPtr uiParam, IntPtr progress, IntPtr iid, IntPtr destination, uint flags, IntPtr problems);
        [PreserveSig] int CopyProps(IntPtr props, IntPtr uiParam, IntPtr progress, IntPtr iid, IntPtr destination, uint flags, IntPtr problems);
        [PreserveSig] int GetNamesFromIDs(IntPtr tags, IntPtr guid, uint flags, IntPtr count, IntPtr names);
        [PreserveSig] int GetIDsFromNames(uint count, IntPtr names, uint flags, IntPtr tags);
        // IMAPIContainer
        [PreserveSig] int GetContentsTable(uint flags, out IntPtr table);
        [PreserveSig] int GetHierarchyTable(uint flags, out IntPtr table);
        [PreserveSig] int OpenEntry(uint size, IntPtr entry, IntPtr iid, uint flags, out uint type, out IntPtr value);
        [PreserveSig] int SetSearchCriteria(IntPtr restriction, IntPtr containers, uint flags);
        [PreserveSig] int GetSearchCriteria(uint flags, out IntPtr restriction, out IntPtr containers, out uint state);
        // IMAPIFolder
        [PreserveSig] int CreateMessage(IntPtr iid, uint flags, [MarshalAs(UnmanagedType.IUnknown)] out object message);
    }

    internal static class Mapi
    {
        private static readonly Guid ConverterSession = new Guid("4e3a7680-b77a-11d0-9da5-00c04fd65685");
        private static Guid _iidMessage = new Guid("00020307-0000-0000-C000-000000000046");

        private const uint CcsfSmtp = 0x02, CcsfIncludeBcc = 0x20;
        private const uint MessageFlags = 0x0E070003, DeliveryTime = 0x0E060040, SubmitTime = 0x00390040;
        private const int MsgFlagRead = 1;

        [DllImport("shlwapi.dll", CharSet = CharSet.Unicode)]
        private static extern int SHCreateStreamOnFileEx(string file, uint mode, uint attributes, bool create, IStream? template, out IStream stream);

        /// <summary>
        /// Remplit un message jamais enregistré avec l'original, puis le dit lu et pas un brouillon, à sa date.
        /// </summary>
        public static void Fill(object message, string emlPath)
        {
            MailDates dates;
            using (var file = System.IO.File.OpenRead(emlPath)) dates = MailDates.Read(file);

            var converter = (IConverterSession)Activator.CreateInstance(Type.GetTypeFromCLSID(ConverterSession, true));
            IStream? stream = null;
            var unknown = Marshal.GetIUnknownForObject(message);
            var target = IntPtr.Zero;
            try
            {
                Marshal.ThrowExceptionForHR(Marshal.QueryInterface(unknown, ref _iidMessage, out target));
                // STGM_READ | STGM_SHARE_DENY_WRITE
                Marshal.ThrowExceptionForHR(SHCreateStreamOnFileEx(emlPath, 0x20, 0, false, null, out stream));
                Marshal.ThrowExceptionForHR(converter.MIMEToMAPI(stream, target, IntPtr.Zero, CcsfSmtp | CcsfIncludeBcc));

                var props = (IMapiProp)message;
                // PR_MESSAGE_FLAGS ne s'écrit qu'avant le premier SaveChanges : sans MSGFLAG_UNSENT, pas de brouillon.
                Marshal.ThrowExceptionForHR(Set(props, MessageFlags, MsgFlagRead));
                if (dates.Received != null) Marshal.ThrowExceptionForHR(Set(props, DeliveryTime, dates.Received.Value.ToFileTimeUtc()));
                if (dates.Sent != null) Marshal.ThrowExceptionForHR(Set(props, SubmitTime, dates.Sent.Value.ToFileTimeUtc()));
            }
            finally
            {
                if (target != IntPtr.Zero) Marshal.Release(target);
                Marshal.Release(unknown);
                if (stream != null) Marshal.ReleaseComObject(stream);
                Marshal.ReleaseComObject(converter);
            }
        }

        private const uint EntryId = 0x0FFF0102;

        [DllImport("mapi32.dll")]
        private static extern int MAPIFreeBuffer(IntPtr buffer);

        /// <summary>L'identifiant d'un message enregistré, en hexadécimal comme le modèle objet l'écrit.</summary>
        public static string Identifier(IMapiProp message)
        {
            // SPropTagArray : le nombre d'étiquettes puis les étiquettes.
            var tags = Marshal.AllocHGlobal(8);
            var values = IntPtr.Zero;
            try
            {
                Marshal.WriteInt32(tags, 0, 1);
                Marshal.WriteInt32(tags, 4, unchecked((int)EntryId));
                Marshal.ThrowExceptionForHR(message.GetProps(tags, 0, out var count, out values));
                if (count != 1 || (uint)Marshal.ReadInt32(values) != EntryId) throw new COMException("pas d'identifiant");
                // SBinary à l'octet 8 : longueur, puis pointeur aligné.
                var bytes = new byte[Marshal.ReadInt32(values, 8)];
                Marshal.Copy(Marshal.ReadIntPtr(values, 8 + IntPtr.Size), bytes, 0, bytes.Length);
                return BitConverter.ToString(bytes).Replace("-", "");
            }
            finally
            {
                if (values != IntPtr.Zero) MAPIFreeBuffer(values);
                Marshal.FreeHGlobal(tags);
            }
        }

        /// <summary>Un SPropValue : étiquette, bourrage, valeur à 8 octets. Assez grand en 32 comme en 64 bits.</summary>
        private static int Set(IMapiProp target, uint tag, long value)
        {
            var prop = Marshal.AllocHGlobal(32);
            try
            {
                Marshal.WriteInt64(prop, 0, tag);
                Marshal.WriteInt64(prop, 8, value);
                Marshal.WriteInt64(prop, 16, 0);
                Marshal.WriteInt64(prop, 24, 0);
                return target.SetProps(1, prop, IntPtr.Zero);
            }
            finally
            {
                Marshal.FreeHGlobal(prop);
            }
        }
    }
}
