#!/usr/bin/env python3
"""Lecteur de packs v1 écrit d'après docs/store.md seul, sans le code Rust.

Il prouve que la documentation suffit à relire une archive, et sert de dernier recours.

    pip install blake3 pynacl zstandard
    python3 lecteur_independant.py [--vers DOSSIER] CLE_HEXA PACK...

Vérifie tout, affiche chaque contenu et, avec --vers, l'écrit dans DOSSIER sous son empreinte.
Sort en erreur au premier octet faux. Clé des packs de `fixtures/`, en ASCII :
« cle de test jamais en production ».
"""

import argparse
import pathlib
import struct
import sys
import uuid

import zstandard
from blake3 import blake3
from nacl.bindings import crypto_aead_xchacha20poly1305_ietf_decrypt

CONTEXTE_CHIFFREMENT = "arcmail.store v1 2026-12-21 chiffrement des trames"
CONTEXTE_MAC = "arcmail.store v1 2026-12-21 authentification des en-tetes"
BLOC, DICTIONNAIRE, INDEX = 1, 2, 3
BRUT, ZSTD, ZSTD_DICTIONNAIRE = 0, 1, 2
NATURES = {1: "recette", 2: "partie"}


def exiger(condition, message):
    if not condition:
        raise ValueError(message)


def lire_repertoire(clair, position):
    """Rend [(empreinte, nature, longueur)] et la position qui suit."""
    (nombre,) = struct.unpack_from("<I", clair, position)
    exiger(nombre > 0, "répertoire vide")
    position += 4
    contenus = []
    for _ in range(nombre):
        contenus.append(struct.unpack_from("<32sBQ", clair, position))
        position += 41
    return contenus, position


class Pack:
    def __init__(self, octets, cle):
        self.octets = octets
        self.cle_trames = blake3(cle, derive_key_context=CONTEXTE_CHIFFREMENT).digest()
        self.cle_mac = blake3(cle, derive_key_context=CONTEXTE_MAC).digest()
        self.dictionnaire = None

        entete = octets[:128]
        exiger(len(entete) == 128 and entete[:8] == b"\x89ARCMPK\n", "ce n'est pas un pack")
        exiger(blake3(entete[:96]).digest() == entete[96:], "en-tête abîmé")
        self.version, drapeaux, reserve = struct.unpack_from("<HHI", entete, 8)
        exiger(self.version == 1, f"version {self.version} inconnue")
        exiger(self.mac(entete[:64]) == entete[64:96], "mauvaise clé")
        exiger(drapeaux & ~1 == 0 and reserve == 0, "drapeau inconnu")
        self.pack, self.client = entete[16:32], entete[32:48]
        self.archive, self.creation = struct.unpack_from("<qq", entete, 48)
        self.avec_dictionnaire = drapeaux & 1 == 1

        fin = octets[-240:]
        self.scelle = (
            len(octets) >= 368
            and fin[232:] == b"\x89ARCEND\n"
            and self.mac(fin[:200]) == fin[200:232]
        )
        if self.scelle:
            exiger(fin[:128] == entete, "en-tête et copie différents")
            exiger(blake3(octets[:-240]).digest() == fin[168:200], "empreinte du fichier")
            champs = struct.unpack_from("<QQQQQ", fin, 128)
            self.index, self.longueur_index, self.copie, self.nb_blocs, self.nb_contenus = champs

    def mac(self, octets):
        return blake3(octets, key=self.cle_mac).digest()

    def trame(self, position):
        """Rend (type, codec, clair, longueur sur disque)."""
        entete = self.octets[position : position + 48]
        exiger(len(entete) == 48 and entete[:4] == b"\xa7ARC", f"pas de trame à {position}")
        exiger(blake3(entete[:40]).digest()[:8] == entete[40:], f"en-tête de trame à {position}")
        type_, codec, reserve, longueur = struct.unpack_from("<BBHQ", entete, 4)
        exiger(reserve == 0, "zone réservée")
        chiffre = self.octets[position + 48 : position + 48 + longueur]
        exiger(len(chiffre) == longueur, f"trame coupée à {position}")
        aad = b"arcmail-store-v1" + struct.pack("<H", self.version) + self.client + self.pack
        aad += struct.pack("<Q", position) + entete[:16]
        exiger(len(aad) == 74, "AAD")
        clair = crypto_aead_xchacha20poly1305_ietf_decrypt(
            chiffre, aad, entete[16:40], self.cle_trames
        )
        return type_, codec, clair, 48 + longueur

    def lire_dictionnaire(self, position):
        type_, codec, clair, longueur = self.trame(position)
        exiger((type_, codec) == (DICTIONNAIRE, BRUT), "dictionnaire attendu")
        exiger(blake3(clair[32:]).digest() == clair[:32], "empreinte du dictionnaire")
        return clair[32:], longueur

    def decompresser(self, codec, donnees, longueur):
        if codec == BRUT:
            return donnees
        exiger(codec in (ZSTD, ZSTD_DICTIONNAIRE), f"codec {codec} inconnu")
        dictionnaire = None
        if codec == ZSTD_DICTIONNAIRE:
            # Type automatique : dictionnaire entraîné s'il en porte la signature, sinon contenu brut.
            dictionnaire = zstandard.ZstdCompressionDict(self.dictionnaire)
        lecteur = zstandard.ZstdDecompressor(dict_data=dictionnaire)
        return lecteur.decompress(donnees, max_output_size=longueur)

    def blocs(self):
        """Suit les trames depuis le début, sans l'index. Rend (position, longueur, contenus)."""
        position = 128
        if self.avec_dictionnaire:
            self.dictionnaire, longueur = self.lire_dictionnaire(position)
            position += longueur
        fin = (self.copie or self.index) if self.scelle else len(self.octets)
        while position < fin:
            type_, codec, clair, longueur = self.trame(position)
            exiger(type_ == BLOC, f"bloc attendu à {position}")
            repertoire, debut = lire_repertoire(clair, 0)
            total = sum(taille for _, _, taille in repertoire)
            donnees = self.decompresser(codec, clair[debut:], total)
            exiger(len(donnees) == total, f"longueur du bloc à {position}")
            contenus, debut = [], 0
            for empreinte, nature, taille in repertoire:
                contenu = donnees[debut : debut + taille]
                exiger(blake3(contenu).digest() == empreinte, f"contenu faux à {position}")
                contenus.append((empreinte, nature, contenu))
                debut += taille
            yield position, longueur, contenus
            position += longueur
        exiger(position == fin, "la dernière trame dépasse la zone des blocs")

    def verifier_index(self, blocs):
        type_, codec, clair, longueur = self.trame(self.index)
        exiger((type_, codec) == (INDEX, BRUT), "index attendu")
        exiger(longueur == self.longueur_index, "longueur de l'index")
        exiger(self.index + longueur == len(self.octets) - 240, "l'index ne touche pas la fin")
        (nombre,) = struct.unpack_from("<I", clair, 0)
        position, lus = 4, []
        for _ in range(nombre):
            debut, taille = struct.unpack_from("<QQ", clair, position)
            contenus, position = lire_repertoire(clair, position + 16)
            lus.append((debut, taille, contenus))
        exiger(position == len(clair), "octets en trop dans l'index")
        attendus = [
            (debut, taille, [(e, n, len(c)) for e, n, c in contenus])
            for debut, taille, contenus in blocs
        ]
        exiger(lus == attendus, "index et blocs en désaccord")
        exiger(self.nb_blocs == len(blocs), "nombre de blocs")
        exiger(self.nb_contenus == sum(len(c) for _, _, c in blocs), "nombre de contenus")
        if self.avec_dictionnaire:
            exiger(self.lire_dictionnaire(self.copie)[0] == self.dictionnaire, "copie différente")
        else:
            exiger(self.copie == 0, "copie d'un dictionnaire absent")


def main():
    options = argparse.ArgumentParser(description="Relit et vérifie des packs Arcmail v1.")
    options.add_argument("--vers", type=pathlib.Path, help="dossier où écrire les contenus")
    options.add_argument("cle", type=bytes.fromhex, help="clé du client, 64 caractères hexa")
    options.add_argument("packs", type=pathlib.Path, nargs="+")
    options = options.parse_args()

    for chemin in options.packs:
        pack = Pack(chemin.read_bytes(), options.cle)
        blocs = list(pack.blocs())
        if pack.scelle:
            pack.verifier_index(blocs)
        etat = "scellé" if pack.scelle else "NON SCELLÉ"
        print(f"{chemin.name} : {etat}, pack {uuid.UUID(bytes=pack.pack)}")
        print(f"  client {uuid.UUID(bytes=pack.client)}, archive {pack.archive}")
        for position, _, contenus in blocs:
            for rang, (empreinte, nature, contenu) in enumerate(contenus):
                nom = NATURES.get(nature, f"nature {nature}")
                print(f"  {position}/{rang} {nom} {len(contenu)} octets {empreinte.hex()}")
                if options.vers:
                    options.vers.mkdir(parents=True, exist_ok=True)
                    (options.vers / empreinte.hex()).write_bytes(contenu)
    return 0


if __name__ == "__main__":
    sys.exit(main())
