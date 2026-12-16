package com.crafthost.android

import android.content.Context
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.view.Gravity
import android.widget.Button
import android.widget.TextView

fun Context.dp(value: Int): Int = (value * resources.displayMetrics.density).toInt()

fun Context.chColor(resId: Int): Int = getColor(resId)

fun Context.outlinedBackground(
    fill: Int,
    stroke: Int,
    strokeWidthDp: Int = 1,
    radiusDp: Int = 3,
): GradientDrawable = GradientDrawable().apply {
    setColor(fill)
    setStroke(dp(strokeWidthDp), stroke)
    cornerRadius = dp(radiusDp).toFloat()
}

fun Context.styleButton(button: Button, primary: Boolean, compact: Boolean = false) {
    button.isAllCaps = false
    button.stateListAnimator = null
    button.typeface = Typeface.create("sans-serif", Typeface.BOLD)
    button.textSize = if (compact) 13f else 14f
    if (primary) {
        button.setTextColor(chColor(R.color.ch_on_accent))
        button.background = outlinedBackground(
            chColor(R.color.ch_accent),
            chColor(R.color.ch_accent),
            radiusDp = 3,
        )
    } else {
        button.setTextColor(chColor(R.color.ch_text))
        button.background = outlinedBackground(
            chColor(R.color.ch_card),
            chColor(R.color.ch_line_strong),
            radiusDp = 3,
        )
    }
    button.minHeight = dp(44)
    button.minimumHeight = dp(44)
    button.setPadding(dp(14), dp(8), dp(14), dp(8))
    button.gravity = Gravity.CENTER
}

fun Context.labelText(text: String, sizeSp: Float, colorRes: Int, bold: Boolean = false): TextView =
    TextView(this).apply {
        this.text = text
        textSize = sizeSp
        setTextColor(chColor(colorRes))
        if (bold) typeface = Typeface.create("sans-serif", Typeface.BOLD)
    }
