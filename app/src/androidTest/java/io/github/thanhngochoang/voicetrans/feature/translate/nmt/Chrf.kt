package io.github.thanhngochoang.voicetrans.feature.translate.nmt

/**
 * Sentence chrF (character n-grams up to 6, beta 2, whitespace ignored), 0-100, as in sacrebleu's sentence_chrf.
 * The int8 models give slightly different outputs on each ONNX Runtime build and CPU, so the device tests compare
 * translations with the reference by chrF instead of exact text.
 */
object Chrf {
    fun score(hypothesis: String, reference: String, maxOrder: Int = 6, beta: Double = 2.0): Double {
        val hyp = hypothesis.filterNot { it.isWhitespace() }
        val ref = reference.filterNot { it.isWhitespace() }
        if (hyp.isEmpty() || ref.isEmpty()) return if (hyp == ref) 100.0 else 0.0
        var precision = 0.0
        var recall = 0.0
        var orders = 0
        for (n in 1..maxOrder) {
            val h = ngrams(hyp, n)
            val r = ngrams(ref, n)
            if (h.isEmpty() || r.isEmpty()) break
            val matches = h.entries.sumOf { (g, c) -> minOf(c, r[g] ?: 0) }.toDouble()
            precision += matches / h.values.sum()
            recall += matches / r.values.sum()
            orders++
        }
        precision /= orders
        recall /= orders
        if (precision + recall == 0.0) return 0.0
        val b2 = beta * beta
        return 100 * (1 + b2) * precision * recall / (b2 * precision + recall)
    }

    private fun ngrams(s: String, n: Int): Map<String, Int> =
        if (s.length < n) emptyMap() else s.windowed(n).groupingBy { it }.eachCount()
}
