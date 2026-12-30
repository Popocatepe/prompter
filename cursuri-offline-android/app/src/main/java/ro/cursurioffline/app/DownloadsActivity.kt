package ro.cursurioffline.app

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import androidx.recyclerview.widget.DiffUtil
import androidx.recyclerview.widget.ListAdapter
import androidx.recyclerview.widget.RecyclerView
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import ro.cursurioffline.app.databinding.ActivityDownloadsBinding
import ro.cursurioffline.app.databinding.RowDownloadBinding

class DownloadsActivity : AppCompatActivity() {
    private lateinit var ui: ActivityDownloadsBinding
    private val adapter = Rows()
    private val refresh = {
        val all = DownloadStore.all().reversed()
        adapter.submitList(all)
        ui.empty.visibility = if (all.isEmpty()) View.VISIBLE else View.GONE
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        ui = ActivityDownloadsBinding.inflate(layoutInflater)
        setContentView(ui.root)
        padForSystemBars(ui.root)
        ui.toolbar.setNavigationOnClickListener { finish() }
        ui.toolbar.setOnMenuItemClickListener { item ->
            when (item.itemId) {
                R.id.stopAll -> DownloadService.cancelAll()
                R.id.retryAll -> DownloadService.enqueue(this, DownloadStore.all().filter { it.state == State.FAILED || it.state == State.CANCELLED })
            }
            true
        }
        ui.list.adapter = adapter
        ui.list.itemAnimator = null
    }

    override fun onStart() { super.onStart(); DownloadStore.listen(refresh) }
    override fun onStop() { DownloadStore.unlisten(refresh); super.onStop() }

    private fun open(d: Download) {
        if (d.outputs.size < 2) return open((d.outputs.firstOrNull()?.uri ?: d.uri)?.let(Uri::parse) ?: return)
        val labels = d.outputs.map { it.name.removePrefix(d.name).removePrefix(" - ").removePrefix(".") }.toTypedArray()
        MaterialAlertDialogBuilder(this).setTitle(d.name).setItems(labels) { _, i -> open(Uri.parse(d.outputs[i].uri)) }.show()
    }

    private fun open(uri: Uri) {
        val view = Intent(Intent.ACTION_VIEW).setDataAndType(uri, contentResolver.getType(uri) ?: "*/*").addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        try { startActivity(view) } catch (e: ActivityNotFoundException) { Toast.makeText(this, R.string.no_player, Toast.LENGTH_LONG).show() }
    }

    private fun confirmRemove(d: Download) {
        MaterialAlertDialogBuilder(this).setTitle(d.name)
            .setPositiveButton(R.string.delete) { _, _ ->
                DownloadStore.remove(d.id)
                DownloadService.workDir(this, d.id).deleteRecursively()
            }
            .setNegativeButton(R.string.cancel, null).show()
    }

    private inner class Row(val b: RowDownloadBinding) : RecyclerView.ViewHolder(b.root)

    private inner class Rows : ListAdapter<Download, Row>(object : DiffUtil.ItemCallback<Download>() {
        override fun areItemsTheSame(a: Download, b: Download) = a.id == b.id
        override fun areContentsTheSame(a: Download, b: Download) = a == b
    }) {
        override fun onCreateViewHolder(parent: ViewGroup, type: Int) =
            Row(RowDownloadBinding.inflate(LayoutInflater.from(parent.context), parent, false))

        override fun onBindViewHolder(row: Row, position: Int) {
            val d = getItem(position)
            row.b.title.text = d.name
            row.b.state.text = when (d.state) {
                State.QUEUED -> getString(R.string.st_queued)
                State.RUNNING -> getString(R.string.st_running, d.progress)
                State.MUXING -> getString(R.string.st_muxing)
                State.DONE -> getString(R.string.st_done, d.folder)
                State.FAILED -> d.message
                State.CANCELLED -> getString(R.string.st_cancelled)
            }
            row.b.progress.visibility = if (d.state == State.RUNNING) View.VISIBLE else View.GONE
            row.b.progress.progress = d.progress
            row.b.action.setText(if (d.active) R.string.cancel else if (d.state == State.DONE) R.string.open else R.string.retry)
            row.b.action.setOnClickListener {
                when {
                    d.active -> DownloadService.cancel(d.id)
                    d.state == State.DONE -> open(d)
                    else -> DownloadService.enqueue(this@DownloadsActivity, d)
                }
            }
            row.itemView.setOnLongClickListener { if (!d.active) confirmRemove(d); true }
        }
    }
}
