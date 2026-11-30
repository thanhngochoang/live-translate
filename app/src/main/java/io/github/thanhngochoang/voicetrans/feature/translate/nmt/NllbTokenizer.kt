package io.github.thanhngochoang.voicetrans.feature.translate.nmt

import java.io.InputStream
import java.text.Normalizer

/**
 * NLLB SentencePiece BPE tokenizer.
 *
 * The published model keeps only the English + Vietnamese part of NLLB's 256k vocabulary (scripts/export-nmt.py):
 * [keptIds] lists the original Hugging Face id of every model id, in order (model id = line number). Text is encoded
 * with the full SentencePiece model, exactly as Hugging Face does, then each original id is mapped to its model id. A
 * piece outside the kept vocabulary (rare: ~0.3% of tokens) is split greedily into the longest kept pieces, or <unk>.
 * Without [keptIds] the ids are the original ones (untrimmed model).
 */
class NllbTokenizer(spmModel: InputStream, val meta: NmtMeta, keptIds: IntArray? = null) : SubwordTokenizer {

    private val sp = SentencePieceModel.load(spmModel)

    /**
     * Model id -> original HF id, or null when the model uses the original ids. A trimmed model's meta holds remapped
     * language-token ids, which are below the kept vocabulary size; an untrimmed model's (e.g. 256047) are not, so a
     * kept_ids.txt left beside an untrimmed model is ignored.
     */
    private val kept: IntArray? = keptIds?.takeIf { (meta.srcLangToken ?: DEFAULT_SRC_LANG) < it.size }
    private val oldToNew: Map<Int, Int>? = kept?.let { ids -> HashMap<Int, Int>(ids.size * 2).apply { ids.forEachIndexed { i, o -> put(o, i) } } }

    /** Kept piece text -> model id, for splitting pieces outside the kept vocabulary. */
    private val keptPieces: Map<String, Int>? = kept?.let { ids ->
        HashMap<String, Int>(ids.size * 2).apply {
            ids.forEachIndexed { i, o -> pieceOf(o)?.let { put(it, i) } }
        }
    }
    private val maxKeptPieceLen = keptPieces?.keys?.maxOfOrNull { it.length } ?: 0

    private val spaceTokenId = toModelIds(sp.pieceToIndex["▁"]?.let { it + 1 } ?: 248059).first()

    override fun encode(text: String): IntArray {
        val prefix = meta.srcLangToken ?: DEFAULT_SRC_LANG
        val eos = meta.eos

        if (text.isEmpty()) {
            return intArrayOf(prefix, eos)
        }
        if (text.isBlank()) {
            return intArrayOf(prefix, spaceTokenId, eos)
        }

        // NFKC normalization
        var norm = Normalizer.normalize(text, Normalizer.Form.NFKC)
        norm = norm.trim().replace(Regex("\\s+"), " ")
        if (!norm.startsWith(" ")) {
            norm = " $norm"
        }
        norm = norm.replace(' ', '▁')

        // Initial character tokens
        val symbols = ArrayList<String>(norm.length)
        for (i in norm.indices) {
            symbols.add(norm[i].toString())
        }

        // BPE merges
        while (symbols.size >= 2) {
            var bestPairIdx = -1
            var bestScore = Float.NEGATIVE_INFINITY
            var bestMerged: String? = null

            for (i in 0 until symbols.size - 1) {
                val pair = symbols[i] + symbols[i + 1]
                val idx = sp.pieceToIndex[pair]
                if (idx != null) {
                    val score = sp.scores[idx]
                    if (score > bestScore) {
                        bestScore = score
                        bestPairIdx = i
                        bestMerged = pair
                    }
                }
            }

            if (bestPairIdx == -1 || bestMerged == null) {
                break
            }

            symbols[bestPairIdx] = bestMerged
            symbols.removeAt(bestPairIdx + 1)
        }

        val out = ArrayList<Int>(symbols.size + 2)
        out.add(prefix)
        for (s in symbols) {
            val idx = sp.pieceToIndex[s]
            val hfId = if (idx != null) {
                when (idx) {
                    0 -> 3 // <unk>
                    1 -> 0 // <s>
                    2 -> 2 // </s>
                    else -> idx + 1
                }
            } else {
                meta.unk
            }
            out.addAll(toModelIds(hfId))
        }
        out.add(eos)
        return out.toIntArray()
    }

    override fun decode(ids: IntArray): String {
        val sb = StringBuilder()
        for (id in ids) {
            val hfId = if (kept != null) kept.getOrNull(id) ?: continue else id
            if (hfId in 0..3 || hfId >= 256000) {
                continue
            }
            pieceOf(hfId)?.let { sb.append(it) }
        }
        return sb.toString().replace('▁', ' ').trim()
    }

    /** SentencePiece text of an original HF id (fairseq offset: HF id = SentencePiece index + 1). */
    private fun pieceOf(hfId: Int): String? {
        if (hfId in 0..3 || hfId >= 256000) return null
        return sp.pieces.getOrNull(hfId - 1)
    }

    /** Original HF id -> model ids: itself, its kept id, or the longest kept pieces it splits into. */
    private fun toModelIds(hfId: Int): List<Int> {
        val map = oldToNew ?: return listOf(hfId)
        map[hfId]?.let { return listOf(it) }
        val piece = pieceOf(hfId) ?: return listOf(meta.unk)
        val pieces = keptPieces!!
        val out = ArrayList<Int>()
        var i = 0
        while (i < piece.length) {
            var j = minOf(piece.length, i + maxKeptPieceLen)
            var found = -1
            while (j > i) {
                val id = pieces[piece.substring(i, j)]
                if (id != null) { found = id; break }
                j--
            }
            if (found >= 0) {
                out.add(found); i = j
            } else {
                out.add(meta.unk); i++
            }
        }
        return out
    }

    companion object {
        private const val DEFAULT_SRC_LANG = 256047 // eng_Latn in the original vocabulary

        /** Parses kept_ids.txt: one original HF id per line. */
        fun readKeptIds(stream: InputStream): IntArray =
            stream.bufferedReader().readLines().mapNotNull { it.trim().takeIf(String::isNotEmpty)?.toInt() }.toIntArray()
    }
}
