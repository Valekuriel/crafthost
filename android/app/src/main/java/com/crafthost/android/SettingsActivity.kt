package com.crafthost.android

import android.app.Activity
import android.content.Context
import android.os.Bundle
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView

class SettingsActivity : Activity() {
    private lateinit var urlInput: EditText
    private lateinit var errorLabel: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val prefs = getSharedPreferences(ServerUrl.PREFS, Context.MODE_PRIVATE)
        val saved = ServerUrl.normalize(prefs.getString(ServerUrl.KEY_URL, ServerUrl.DEFAULT) ?: ServerUrl.DEFAULT)
            ?: ServerUrl.DEFAULT

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(chColor(R.color.ch_bg))
        }

        val toolbar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(chColor(R.color.ch_bg))
            setPadding(dp(8), dp(6), dp(12), dp(6))
        }
        val back = Button(this).apply {
            text = "‹"
            textSize = 24f
            setPadding(0, 0, 0, 0)
            minWidth = dp(44)
            minimumWidth = dp(44)
            setOnClickListener { finish() }
        }
        styleButton(back, primary = false, compact = true)
        back.setTextColor(chColor(R.color.ch_accent))
        toolbar.addView(back, LinearLayout.LayoutParams(dp(44), dp(44)))

        val title = labelText(getString(R.string.settings_title), 19f, R.color.ch_strong, bold = true)
        toolbar.addView(title, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
            marginStart = dp(6)
        })
        root.addView(toolbar, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))

        root.addView(View(this).apply { setBackgroundColor(chColor(R.color.ch_line)) }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(1)))

        val content = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(18), dp(18), dp(18), dp(24))
        }

        content.addView(labelText("PANEL ADDRESS", 11f, R.color.ch_accent, bold = true), LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.WRAP_CONTENT,
        ).apply { bottomMargin = dp(6) })

        urlInput = EditText(this).apply {
            setText(saved)
            hint = ServerUrl.DEFAULT
            setHintTextColor(chColor(R.color.ch_muted))
            setTextColor(chColor(R.color.ch_strong))
            textSize = 16f
            isSingleLine = true
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setPadding(dp(12), dp(10), dp(12), dp(10))
            minHeight = dp(48)
            background = outlinedBackground(chColor(R.color.ch_input), chColor(R.color.ch_line), radiusDp = 3)
            setOnFocusChangeListener { _, focused ->
                background = outlinedBackground(
                    chColor(R.color.ch_input),
                    if (focused) chColor(R.color.ch_accent) else chColor(R.color.ch_line),
                    radiusDp = 3,
                )
            }
        }
        content.addView(urlInput, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))

        errorLabel = labelText("", 12f, R.color.ch_red)
        errorLabel.visibility = View.GONE
        content.addView(errorLabel, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(6)
        })

        val help = labelText(
            "Default for the Android emulator: ${ServerUrl.DEFAULT}\n\n" +
                "On a real phone, enter this PC's LAN address, for example https://192.168.1.20:8443/.\n\n" +
                "Crafthost accepts a local self-signed certificate only for 10.0.2.2, 127.0.0.1, localhost and private LAN addresses. " +
                "Other addresses must have a trusted certificate. The app only loads the address you enter here.",
            12.5f,
            R.color.ch_muted,
        ).apply {
            setLineSpacing(0f, 1.15f)
        }
        content.addView(help, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(8)
        })

        val save = Button(this).apply {
            text = "Save address"
            setOnClickListener {
                val normalized = ServerUrl.normalize(urlInput.text.toString())
                if (normalized == null) {
                    errorLabel.text = "Enter a full http or https address, for example ${ServerUrl.DEFAULT}"
                    errorLabel.visibility = View.VISIBLE
                    return@setOnClickListener
                }
                getSharedPreferences(ServerUrl.PREFS, Context.MODE_PRIVATE)
                    .edit()
                    .putString(ServerUrl.KEY_URL, normalized)
                    .apply()
                setResult(RESULT_OK)
                finish()
            }
        }
        styleButton(save, primary = true)
        content.addView(save, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(18)
        })

        val reset = Button(this).apply {
            text = "Reset to default"
            setOnClickListener {
                urlInput.setText(ServerUrl.DEFAULT)
                urlInput.setSelection(urlInput.text.length)
                errorLabel.visibility = View.GONE
            }
        }
        styleButton(reset, primary = false)
        content.addView(reset, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(10)
        })

        val cancel = Button(this).apply {
            text = "Cancel"
            setOnClickListener { finish() }
        }
        styleButton(cancel, primary = false)
        content.addView(cancel, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(10)
        })

        val scroll = ScrollView(this).apply {
            isFillViewport = true
            addView(content)
        }
        root.addView(scroll, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        setContentView(root)
    }
}
