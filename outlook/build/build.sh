#!/bin/sh
# Dans le conteneur, depuis outlook/ : essais, complément, paquet MSI, puis contrôle de son contenu.
set -eu
version=$(sed -n 's:.*<Version>\(.*\)</Version>.*:\1:p' Directory.Build.props)
# Sans bin ni obj : les sources arrivent avec leurs dates, qu'une compilation incrémentale lirait mal.
rm -rf dist src/*/bin src/*/obj tests/*/bin tests/*/obj
# Des essais en échec n'arrêtent pas la suite : tout se corrige d'un coup, et le script échoue à la fin.
status=0
dotnet test --project tests/Core.Tests -c Release || status=1
dotnet restore src/AddIn --locked-mode
dotnet build src/AddIn -c Release -o dist/app --nologo --no-restore
webview=$(sed -n 's:.*"Microsoft.Web.WebView2" Version="\([^"]*\)".*:\1:p' src/AddIn/Arcmail.Outlook.csproj)
cp "$NUGET_PACKAGES/microsoft.web.webview2/$webview/LICENSE.txt" dist/app/WebView2-LICENSE.txt
cp "$NUGET_PACKAGES/microsoft.web.webview2/$webview/NOTICE.txt" dist/app/WebView2-NOTICE.txt
cp LICENSE.txt dist/app/LICENSE.txt
# Le paquet NuGet la copie aussi ; rien ne s'en sert.
rm dist/app/Microsoft.Web.WebView2.Wpf.dll
msi="dist/Arcmail-Outlook-$version.msi"
x86_64-w64-mingw32-gcc -shared -Os -s -Wall -Werror -municode -static-libgcc -Wl,--kill-at -o dist/outlookcheck.dll installer/outlookcheck.c -lmsi
wixl --arch x64 --ext ui -I installer -D Version="$version" -D App=dist/app -o "$msi" installer/Arcmail.wxs
echo "--- $msi"
python3 installer/finish.py "$msi" dist/app
if [ "$status" != 0 ]; then rm -f "$msi"; echo "essais en échec : pas de paquet"; fi
exit "$status"
