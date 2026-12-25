# Journal d'un client (`arcmail-journal`)

```
journal/
  lock                        verrou du seul écrivain
  AAAA-MM.jsonl               entrées, une par ligne, en ajout seul
  seals/AAAA-MM-JJ.json       sceau d'un jour UTC qui a des entrées
  anchors/JJ.<ancre>.tsq|tsr  requête et réponse RFC 3161 ; .done réussi, .err en attente
  scrub/<jour>-<seq>.json     rapports de contrôle
  replaced/NNNN/              journal abîmé remplacé, gardé tel quel ; NNNN.json : ses empreintes
  damaged/*.partial           lignes incomplètes mises de côté
```

## Format exact

Ligne (UTF-8, sans espace, ordre fixe, `\n` final, 64 Kio au plus) :

`{"v":1,"seq":N,"ts":"AAAA-MM-JJThh:mm:ss.ffffffZ","actor":{…},"type":"…","data":{…},"prev":"<hex>","hash":"<hex>"}`

- `hash` = BLAKE3 de tous les octets de la ligne avant `,"hash":"` (les 75 derniers octets, hors `\n`, sont exclus). Vérifiable avec `b3sum`, sans re-sérialiser.
- `prev` = `hash` de l'entrée précédente ; pour `seq` 1, `BLAKE3::derive_key("arcmail journal v1 genesis", <16 octets du TenantId>)`.
- `ts` est l'heure de confiance ([meta.md](meta.md)) : elle ne suit pas une horloge qui saute. Si celle du serveur s'en écarte de plus de cinq minutes, elle est gardée juste après : `"ts":"…","raw_ts":"…","actor":…`, sinon `raw_ts` est absent. `data.at`, quand il existe, est l'heure du serveur au moment du fait.
- `seq` part de 1, sans trou. Le fichier est celui du mois de la plus grande date vue. Un recul de cinq minutes au plus garde la date de l'entrée précédente ; au-delà, on reste dans le fichier courant et `verify` le signale.
- Sceau (une ligne JSON) : `v, tenant, day, first_seq, last_seq, count, head, prev_seal` (BLAKE3 du sceau précédent ; genèse pour le premier). Son BLAKE3 est inscrit au journal (`seal`). Un jour sans entrée (serveur arrêté) n'a pas de sceau : `prev_seal` et `first_seq` du suivant prouvent qu'il n'y avait rien entre les deux. Serveur en marche, chaque jour a au moins l'entrée du sceau de la veille.
- Aucun contenu de mail, sujet, texte recherché, identifiant saisi ni mot de passe : identifiants, compteurs, empreintes, codes. `digest` d'un lot = BLAKE3 des `raw_hash` triés et concaténés. Type inconnu : conservé, lisible, vérifiable.

## Vérifier un horodatage (tiers)

    openssl ts -verify -data seals/JJ.json -in anchors/JJ.<ancre>.tsr -CAfile ca-de-l-autorite.pem

(`-untrusted tsa.pem` si le jeton n'embarque pas les intermédiaires.) Arcmail contrôle statut, nonce et empreinte SHA-256, **pas la signature ni les certificats** : seule cette commande le fait. Le réseau est fourni par l'appelant (`Transport` : octets `application/timestamp-query` vers octets).

DER écrit à la main (`tsp.rs`) : requête fixe, quatre champs lus dans la réponse ; `x509-tsp` stable date de 2023 et demanderait aussi `cms`. Une réponse BER à longueurs indéfinies est refusée (ancrage en attente, visible). Fixtures : `tests/fixtures/gen.sh`.

## Ce que le journal prouve

- Toute modification, suppression, insertion ou permutation de lignes **à l'intérieur** de la chaîne.
- Avec les sceaux : une fin coupée proprement, une réécriture partielle. Avec un jeton RFC 3161 vérifié : le sceau existait à cette date. Avec la copie externe (`verify_export`) : une réécriture complète.

## Ce qu'il ne prouve pas

- **Sans sceau, une coupure propre en fin de journal est invisible** (`clean_truncation_is_seen_only_through_seals`). Ce qui suit le dernier sceau ancré n'est pas protégé : l'opérateur peut le réécrire.
- Un sceau gardé sur le même serveur ne prouve rien face à l'opérateur, qui peut tout recalculer. La preuve vient des ancres ; un dossier externe où il peut écrire n'en est pas une. Effacer tout `journal/` ne se voit que de l'extérieur.
- Ni l'exactitude de ce qui est écrit (acteur, heure), ni que tout événement a été journalisé, ni l'intégrité des packs.

## Comportement

- `append` rend après `fdatasync`. Un lot n'est pas atomique : après un arrêt brutal son début peut rester.
- Ligne finale incomplète : copiée dans `damaged/`, coupée, puis journalisée. Ligne abîmée ailleurs, ou désaccord avec le dernier sceau : ouverture refusée, rien n'est modifié. `check_writable(dir, tenant)` le dit sans rien ouvrir. `verify(dir, …)` reste utilisable. Restaurer une sauvegarde, ou `replace_damaged`, sur demande d'un administrateur : l'ancien journal est déplacé en entier sous `replaced/`, le nouveau commence par `journal_replaced`, qui cite son empreinte et ses anomalies, et `verify` contrôle les deux pour toujours (`VerifyReport::replaced`). Un arrêt en route se termine à l'ouverture suivante. Après une erreur d'écriture, rouvrir.
- `open` et `verify` relisent tout (linéaire). `read` saute les mois antérieurs et rend des pages de 10 000 entrées au plus. Les anomalies sans numéro (fichiers, sceaux) sortent quelle que soit la plage.
- Un jour est fini à l'heure de confiance seulement. Tant qu'elle attend une confirmation, rien n'est scellé ; `first_unsealed` dit quel jour attend, et le moteur en fait une alerte. Au démarrage, une avance de moins de sept jours est crue : le jour en cours est alors scellé trop tôt, et la suite s'inscrit sur un jour à venir jusqu'à ce que l'heure la rattrape. Une heure fausse confirmée par erreur, puis corrigée : `verify` garde le recul, et les entrées d'après attendent le jour confirmé à tort.
- `verify` compare aussi les preuves d'ancrage à ce que dit le journal : `anchored` porte le nom et l'empreinte de chacune (`receipts`), et le jeton `rfc3161` est attendu même pour une entrée d'avant, qui ne le nommait pas. Absente ou différente : `anchor_mismatch`. Elle n'est jamais refaite d'office, la nouvelle daterait d'aujourd'hui : la reprendre d'une sauvegarde.
- Les ancres sont à redonner à chaque ouverture (`with_anchor`) ; `pending_anchors` ne liste que celles-là. `seal_day` et `scrub` sont à planifier par l'appelant (art. 10 Olico).
- À valider avec un spécialiste : valeur légale de l'autorité d'horodatage choisie (ZertES pour un horodatage qualifié suisse).
